# nixdrv

> **This crate has moved.** nixdrv 0.4.1 is its last release here: the code now lives in
> [Industrial/id_vdrv](https://github.com/Industrial/id_vdrv) as the crate
> [`id_vdrv`](https://crates.io/crates/id_vdrv), binary `vdrv`. Its store paths are now Nix's own (nixdrv's base32 was MSB-first). Old releases stay on
> crates.io and are not yanked.

Derivation ATerm/JSON parse, field projection, and content-addressed store-path helpers on [id_effect](https://github.com/).

**Doctrine:** pure derivation algebra (`parse`, `project`, `fixed_output_path`); input bytes via the `DrvSourceService` capability (nixq's `JsonSource`: a file or stdin `-`) inside `effect!`; each command returns a typed report rendered at the edge; CLI = `id_effect_cli::run_main` (exit 0 ok, 1 typed failure, 2 usage, 101 defect, 130 Ctrl-C).

## Library

- `parse_drv_aterm` — classic Nix `.drv` ATerm
- `Derivation::from_json` — `nix derivation show`, bare JSON, eval-like projections
- `project` — selective field export for assay consumers
- `fixed_output_path` / `text_path` — CA store-path computation (no FS NAR walker)

Assay and nixq depend on this crate for derivation-shaped values.

## Packaging (v1)

Devenv + moon only (`devenv shell -- cargo test -p nixdrv`). No NixOS module yet.

## Non-goals

- Building or realising derivations
- Walking the filesystem to compute NAR hashes
- Full Nix evaluator / store protocol
