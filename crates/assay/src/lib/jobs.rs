//! How many cases run at once: bounded by the CPUs and by the memory there is to spend.
//!
//! Every parallel case is a `nix eval` process, and one evaluating NixOS modules peaks around
//! 0.5–2 GiB. Sizing by CPU count alone put 32 of them (≈14 GiB) on a 32-thread host and got the
//! run OOM-killed inside an 8 GiB scope. So the default is `min(cpus, budget / JOB_MEMORY)`,
//! where the budget is the smaller of the host's `MemAvailable` and the room left in this
//! process's own cgroup (`memory.max - memory.current`). `ASSAY_JOBS` and `--jobs` override it.

use std::path::Path;

/// Memory set aside per parallel `nix eval`: most stay under 0.7 GiB, but a suite that
/// evaluates whole NixOS systems grows past 2 GiB, so budget for the heavy ones.
pub const JOB_MEMORY: u64 = 1536 * 1024 * 1024;

/// `min(cpus, budget / JOB_MEMORY)`, at least 1; an unknown budget leaves the CPU bound alone.
pub fn jobs_for(cpus: usize, budget: Option<u64>) -> usize {
  let cpus = cpus.max(1);
  match budget {
    None => cpus,
    Some(bytes) => {
      let by_memory = usize::try_from(bytes / JOB_MEMORY).unwrap_or(usize::MAX);
      cpus.min(by_memory).max(1)
    }
  }
}

/// `MemAvailable` from `/proc/meminfo` text, in bytes.
pub fn parse_mem_available(meminfo: &str) -> Option<u64> {
  meminfo.lines().find_map(|line| {
    let rest = line.strip_prefix("MemAvailable:")?;
    let kib: u64 = rest.trim().trim_end_matches("kB").trim().parse().ok()?;
    kib.checked_mul(1024)
  })
}

/// The cgroup v2 path from `/proc/self/cgroup` text (the `0::<path>` line).
pub fn parse_cgroup_path(proc_self_cgroup: &str) -> Option<&str> {
  proc_self_cgroup
    .lines()
    .find_map(|line| line.strip_prefix("0::"))
    .map(str::trim)
}

/// Room left under a cgroup's `memory.max` (`"max"` = no limit = `None`).
pub fn cgroup_room(memory_max: &str, memory_current: &str) -> Option<u64> {
  let max = memory_max.trim();
  if max == "max" {
    return None;
  }
  let max: u64 = max.parse().ok()?;
  let current: u64 = memory_current.trim().parse().ok()?;
  Some(max.saturating_sub(current))
}

/// The smaller of two optional budgets.
pub fn tighter(a: Option<u64>, b: Option<u64>) -> Option<u64> {
  match (a, b) {
    (Some(x), Some(y)) => Some(x.min(y)),
    (x, None) => x,
    (None, y) => y,
  }
}

/// `ASSAY_JOBS` as a positive count; anything else is ignored.
pub fn parse_jobs_env(value: Option<&str>) -> Option<usize> {
  value?.trim().parse::<usize>().ok().filter(|n| *n > 0)
}

/// The memory budget of this process, read from `/proc` and `/sys/fs/cgroup` (edge).
pub fn memory_budget() -> Option<u64> {
  let read = |p: &Path| std::fs::read_to_string(p).ok();
  let host = read(Path::new("/proc/meminfo")).and_then(|t| parse_mem_available(&t));
  let cgroup = read(Path::new("/proc/self/cgroup")).and_then(|t| {
    let rel = parse_cgroup_path(&t)?.trim_start_matches('/').to_string();
    // Walk up: a limit may sit on any ancestor (a scope inside a slice).
    let mut dir = Path::new("/sys/fs/cgroup").join(rel);
    let mut room: Option<u64> = None;
    loop {
      if let (Some(max), Some(cur)) = (
        read(&dir.join("memory.max")),
        read(&dir.join("memory.current")),
      ) {
        room = tighter(room, cgroup_room(&max, &cur));
      }
      if dir == Path::new("/sys/fs/cgroup") || !dir.pop() {
        break;
      }
    }
    room
  });
  tighter(host, cgroup)
}

#[cfg(test)]
mod tests {
  use super::*;

  const GIB: u64 = 1024 * 1024 * 1024;

  #[test]
  fn memory_bounds_the_cpu_count() {
    // 32 threads in an 8 GiB scope: 5 jobs, not 32.
    assert_eq!(jobs_for(32, Some(8 * GIB)), 5);
  }

  #[test]
  fn cpus_bound_when_memory_is_plenty() {
    assert_eq!(jobs_for(4, Some(64 * GIB)), 4);
  }

  #[test]
  fn never_below_one() {
    assert_eq!(jobs_for(32, Some(0)), 1);
    assert_eq!(jobs_for(0, None), 1);
  }

  #[test]
  fn unknown_budget_leaves_cpus() {
    assert_eq!(jobs_for(16, None), 16);
  }

  #[test]
  fn mem_available_is_read_in_bytes() {
    let t = "MemTotal:       64000000 kB\nMemFree:  1 kB\nMemAvailable:   8388608 kB\n";
    assert_eq!(parse_mem_available(t), Some(8 * GIB));
    assert_eq!(parse_mem_available("MemTotal: 1 kB\n"), None);
    assert_eq!(parse_mem_available("MemAvailable: lots kB\n"), None);
  }

  #[test]
  fn cgroup_path_is_the_v2_line() {
    let t = "1:name=systemd:/x\n0::/user.slice/app.slice/run-1.scope\n";
    assert_eq!(
      parse_cgroup_path(t),
      Some("/user.slice/app.slice/run-1.scope")
    );
    assert_eq!(parse_cgroup_path("1:cpu:/x\n"), None);
  }

  #[test]
  fn cgroup_room_is_max_minus_current() {
    assert_eq!(cgroup_room("8589934592\n", "1073741824\n"), Some(7 * GIB));
    assert_eq!(cgroup_room("max\n", "5\n"), None);
    assert_eq!(cgroup_room("100", "200"), Some(0));
    assert_eq!(cgroup_room("x", "1"), None);
    assert_eq!(cgroup_room("1", "y"), None);
  }

  #[test]
  fn tighter_takes_the_smaller_known_budget() {
    assert_eq!(tighter(Some(3), Some(5)), Some(3));
    assert_eq!(tighter(Some(5), None), Some(5));
    assert_eq!(tighter(None, Some(4)), Some(4));
    assert_eq!(tighter(None, None), None);
  }

  #[test]
  fn jobs_env_must_be_a_positive_count() {
    assert_eq!(parse_jobs_env(Some(" 6 ")), Some(6));
    assert_eq!(parse_jobs_env(Some("0")), None);
    assert_eq!(parse_jobs_env(Some("many")), None);
    assert_eq!(parse_jobs_env(None), None);
  }

  #[test]
  fn this_host_has_a_budget() {
    // On Linux with /proc mounted, the budget is known and positive.
    if Path::new("/proc/meminfo").exists() {
      assert!(memory_budget().is_some_and(|b| b > 0));
    }
  }
}
