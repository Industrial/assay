//! Memory admission for suite loads and cases.
//!
//! Every `nix eval` assay starts is its own process, and one that evaluates NixOS modules can
//! take gigabytes (a suite in `.dotfiles` peaked at 3.4 GiB). A fixed job count cannot know
//! that in advance: 32 CPUs gave 32 evals, which ran an 8 GiB cgroup out of memory. So a job
//! starts only while the room left ([`crate::jobs::memory_budget`]: `MemAvailable`, bounded by
//! every enclosing cgroup's `memory.max`) covers one heavy eval for it *and* for each job
//! already running. Running jobs are counted again on purpose: a job that has just started has
//! not taken its memory yet, so the room does not show it. A run with nothing running always
//! starts its next job, so a run never stalls, however little room there is.
//!
//! A job that is not admitted waits [`POLL`] and asks again (an id_effect [`Schedule`]).

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use id_effect::{Effect, Schedule, fail, succeed, suspend};

use crate::verdict::InfraError;

/// What one heavy `nix eval` may take: the largest suite measured (3.4 GiB), rounded up.
pub const HEAVY_JOB: u64 = 3584 * 1024 * 1024;
/// How long a job that was not admitted waits before it asks again.
pub const POLL: Duration = Duration::from_millis(100);

/// Reads the memory room now (`None`: no bound known).
pub type Room = Arc<dyn Fn() -> Option<u64> + Send + Sync>;

/// Whether a job may start with `running` jobs already running and `room` bytes left.
pub fn admits(running: usize, room: Option<u64>, heavy: u64) -> bool {
  let needed = heavy.saturating_mul((running as u64).saturating_add(1));
  running == 0 || room.is_none_or(|room| room >= needed)
}

/// Admits jobs while the memory room covers them (see the module docs).
pub struct Gate {
  running: Mutex<usize>,
  room: Room,
  heavy: u64,
}

/// A job that was not admitted this time.
struct Busy;

impl Gate {
  /// A gate reading `room`, budgeting `heavy` bytes for each job.
  pub fn new(room: Room, heavy: u64) -> Arc<Self> {
    Arc::new(Self {
      running: Mutex::new(0),
      room,
      heavy,
    })
  }

  /// The gate over this machine's memory: [`crate::jobs::memory_budget`], [`HEAVY_JOB`].
  pub fn system() -> Arc<Self> {
    Self::new(Arc::new(crate::jobs::memory_budget), HEAVY_JOB)
  }

  /// A gate that admits every job (no memory bound).
  pub fn open() -> Arc<Self> {
    Self::new(Arc::new(|| None), HEAVY_JOB)
  }

  /// How many admitted jobs are running.
  pub fn running(&self) -> usize {
    *self.running.lock().unwrap_or_else(PoisonError::into_inner)
  }

  fn try_enter(&self) -> bool {
    let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
    let admitted = admits(*running, (self.room)(), self.heavy);
    if admitted {
      *running += 1;
    }
    admitted
  }

  fn leave(&self) {
    let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
    *running = running.saturating_sub(1);
  }

  /// Runs `job` once the gate admits it; its place is given back however `job` ends.
  pub fn guard<A: Send + 'static>(
    self: &Arc<Self>,
    job: Effect<A, InfraError>,
  ) -> Effect<A, InfraError> {
    let (enter, exit) = (Arc::clone(self), Arc::clone(self));
    let ask = move || {
      let gate = Arc::clone(&enter);
      suspend(move || {
        if gate.try_enter() {
          succeed(())
        } else {
          fail(Busy)
        }
      })
    };
    Effect::retry(ask, Schedule::spaced(POLL))
      .map_err(|Busy| InfraError::Worker("the memory gate stopped waiting".into()))
      .flat_map(move |()| {
        job.ensuring(suspend(move || {
          exit.leave();
          succeed(())
        }))
      })
  }
}

impl fmt::Debug for Gate {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("Gate")
      .field("running", &self.running())
      .field("heavy", &self.heavy)
      .finish_non_exhaustive()
  }
}

#[cfg(test)]
mod tests {
  use std::sync::atomic::{AtomicUsize, Ordering};

  use id_effect::{expect_exit_failure, expect_exit_success, run_test};

  use super::*;

  const GIB: u64 = 1024 * 1024 * 1024;

  #[test]
  fn admits_the_first_job_whatever_the_room() {
    assert!(admits(0, Some(0), 4 * GIB));
  }

  #[test]
  fn admits_every_job_without_a_bound() {
    assert!(admits(31, None, 4 * GIB));
  }

  #[test]
  fn counts_one_heavy_job_for_each_running_job_and_the_new_one() {
    assert!(admits(1, Some(8 * GIB), 4 * GIB));
    assert!(!admits(1, Some(8 * GIB - 1), 4 * GIB));
    assert!(!admits(2, Some(8 * GIB), 4 * GIB));
  }

  #[test]
  fn does_not_overflow_on_a_huge_budget() {
    assert!(!admits(usize::MAX, Some(u64::MAX - 1), u64::MAX));
  }

  #[test]
  fn an_open_gate_runs_the_job_and_gives_its_place_back() {
    let gate = Gate::open();
    let out = expect_exit_success(run_test(gate.guard(succeed::<u8, InfraError, _>(7))));
    assert_eq!(out, 7);
    assert_eq!(gate.running(), 0);
  }

  #[test]
  fn a_failing_job_gives_its_place_back() {
    let gate = Gate::open();
    let err = expect_exit_failure(run_test(
      gate.guard(fail::<u8, InfraError, _>(InfraError::Io("x".into()))),
    ));
    assert_eq!(err, InfraError::Io("x".into()));
    assert_eq!(gate.running(), 0);
  }

  #[test]
  fn a_job_waits_until_the_room_covers_it() {
    let asked = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&asked);
    let gate = Gate::new(
      Arc::new(move || {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        Some(if n < 3 { 0 } else { 8 * GIB })
      }),
      4 * GIB,
    );
    *gate.running.lock().unwrap() = 1;
    let out = expect_exit_success(run_test(gate.guard(succeed::<u8, InfraError, _>(1))));
    assert_eq!(out, 1);
    assert_eq!(asked.load(Ordering::SeqCst), 4);
    assert_eq!(gate.running(), 1);
  }

  #[test]
  fn debug_shows_running_and_heavy() {
    let shown = format!("{:?}", Gate::open());
    assert!(shown.contains("running: 0"), "{shown}");
    assert!(shown.contains("heavy"), "{shown}");
  }

  #[test]
  fn the_system_gate_admits_a_first_job() {
    assert!(Gate::system().try_enter());
  }
}
