# Prevent agent confusion about transient BashKit script files

Issue #3193: agents write `/tmp` files in one BashKit script and expect them in a later one.

## Summary

Agents using the model-facing `bash` code-mode tool sometimes write files (usually under `/tmp`) in one script and try to read them in a later script. Each run gets a fresh in-memory filesystem, so the later read fails and the agent is confused. This change makes the reset visible: the bash tool report lists files the script left behind (which are now discarded), and the dialect prompt gets a very short note that filesystem changes reset when the script exits. No persistence is added.

## Issue

https://github.com/dobesv/harnx/issues/3193

## Context

### Goals and Non-Goals

- **G1**: When a model-facing `bash` run ends with regular files the script created in the in-memory filesystem, the rendered report includes a compact, capped list of those paths so the agent sees they are discarded.
  - Script `echo x > /tmp/a; mkdir -p /tmp/d; echo y > /tmp/d/b` -> report front matter contains `discarded_files: ["/tmp/a", "/tmp/d/b"]` (sorted).
  - Script `echo hi` (or one that creates then `rm`s a file) -> no `discarded_files` key.
  - More than the cap (5 paths) -> first 5 sorted paths plus an omitted count (`discarded_files_omitted`).
- **G2**: The `DIALECT` prompt text notes briefly that filesystem changes reset when the script exits, without bloating tool descriptions.
- **Non-goals**: Cross-run persistence of any kind (host temp dirs, NATS-backed `/session`, snapshot/restore); detecting reads of missing files; warnings from hooks, middleware, or script-tool execution paths; enabling BashKit's `realfs` feature.

### Decisions and Design

- **Warn-only, no persistence**: Keep per-run isolation intact (`InMemoryFs::new()` per run).
- **Structured handoff**: Add `vfs_files: Vec<String>` with `#[serde(default, skip_serializing_if = "Vec::is_empty")]` to `ScriptRun` (`crates/harnx-script/src/lib.rs`) instead of mutating stderr, keeping stderr byte counts and the trace parser untouched. Non-bash callers (hooks, middleware, script tools) ignore the field.
- **Metadata-only enumeration**: Do not use `InMemoryFs::snapshot` or `vfs_snapshot` (in BashKit 0.21.1 it takes a write lock, materializes lazy files, and clones all file contents up to 100 MB). Instead, walk the owned root `InMemoryFs` (`Arc`) via `read_dir` after `drop(bash)`, after `Completed.at` is recorded, and after timeout/cancel normalization.
- **Completion gating and bounds**: Collect only when final status is a normal completion (`Ok` or `Error`) and caller cancellation is not triggered; timeout and cancel paths skip collection. Bound the walk to 1,000 directories visited and 250 ms wall-clock time, yielding (`tokio::task::yield_now()`) and checking cancellation/budget after each yield and checking cancellation after the loop (so a walk whose last read finishes past 250 ms is kept, while late cancellation still discards it). On incomplete walk, error, or cancellation, return an empty list rather than a partial count.
- **Exclusions and POSIX paths**: Walking the owned root `InMemoryFs` handle excludes mounts like `/attachments` and synthetic `/etc`, `/proc`, `/bin`. Skip `/dev`, collect only regular files (`FileType::File`), join with `bashkit::vfs_join` (POSIX paths even on Windows), and sort. Keep BashKit API usage isolated to `crates/harnx-script/src/bashkit_backend/vfs_files.rs`.
- **Rendering**: Emit `discarded_files` (up to 5 sorted paths, shortened past 120 chars as 59 head + `…` + 59 tail, JSON-style escaped on a single quoted YAML line) and `discarded_files_omitted` in `BashOutcome` front matter (`crates/harnx-runtime/src/bash_provider/discarded_files.rs`), omitted when empty.
- **Prompt wording**: Keep `DIALECT` in `crates/harnx-script/src/description.rs` concise ("cwd /tmp, discarded when the script exits"), within `fixed_tokens < 1100`.

## Tasks

- [x] **T1**: Collect created files in the BashKit backend (`completed`)
  - Added `ScriptRun.vfs_files`, `RunControl.fs`, `crates/harnx-script/src/bashkit_backend/vfs_files.rs`, completion/cancellation/budget gating in `worker.rs`, and unit/backend tests in `crates/harnx-script/src/bashkit_backend/tests/vfs_files.rs`.
- [x] **T2**: Render discarded-files note in bash tool report and shorten prompt note (`completed`)
  - Added `crates/harnx-runtime/src/bash_provider/discarded_files.rs`, wired `BashOutcome` front-matter rendering, updated `DIALECT` and insta snapshot, added `bash_provider/tests/report.rs`, updated `docs/agents/tools.md`, and added `.changeset/bashkit-discarded-files.md`.

## Decisions and learnings

- **BashKit path and snapshot behavior**: BashKit 0.21.1 rejects newlines in path components (`bashkit::fs::limits::find_unsafe_path_char`), and `normalize_path` walks host `Path::components`, which on Windows splits on `\`, so portable VFS tests avoid `\` in filenames while backslash/newline/quote/fence escaping is covered in platform-independent unit tests in `bash_provider/discarded_files.rs`. Using `bashkit::vfs_join` avoids Windows path-separator drift.
- **Deterministic walk stop-point and clock testing**: `walk` delegates to `walk_with(fs, cancel, budget, now: impl Fn() -> Instant, after_read: impl FnMut())`. `vfs_files::tests::parked` drives the future with `Waker::noop()` and an injected `Cell<Instant>` clock (no real sleeps) to pin every yield/post-read stop point, including `cancellation_during_last_read_lists_nothing` and `budget_expiring_during_last_read_keeps_the_listing`.
- **Quality gate and test module structure**:
  - `RunControl.fs` keeps `build_shell` within the 5-parameter `srp_params` limit.
  - `bash_provider/tests.rs` was near the `srp_module` line cap, so report-parsing and discarded-files tests were placed in `bash_provider/tests/report.rs` (cited in `docs/development/script-tools.md`).
  - `admit` returns `Result<_, Box<ScriptRun>>` to satisfy `clippy::result_large_err` after adding `vfs_files`.
  - Shared `run_probe_with_timeout` helper avoids duplicate timeout test code in `bashkit_backend/tests.rs`.
- **Docs reconciled**: `crates/harnx-script/README.md` (`## Execution boundary`), `crates/harnx-script/src/bashkit_backend/vfs_files.rs` module doc, `docs/agents/tools.md`, and `docs/development/script-tools.md` record the VFS listing constraints, caps, and report behavior.
- **Local verification quirk**: Local workspace builds require `PROTOC=/usr/bin/protoc` because vendored `protoc` in `~/.cargo` lacks execute permissions. Verification confirmed `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo nextest` on affected crates, `cargo xtask quality`, and `python3 scripts/check_changesets.py`.
