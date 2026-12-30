# Required verification

[Documentation](../README.md) · [Contributor guide](README.md)

Run the mandatory pipeline and select affected tests.

## Verifying Changes

You MUST run the full verification pipeline before committing:

```sh
cargo build --workspace --all-targets                         # Compile the project and its tests, including sibling bins the e2e tests spawn
cargo fmt --all                                               # Auto-format code (rustup uses rust-toolchain.toml version — matches CI)
cargo clippy --workspace --all-targets -- -D warnings         # Lint — treat warnings as errors
cargo xtask test                                              # Run affected packages without a reusable pass
cargo nextest run --workspace -E 'test(=<name>) | ...' --stress-count=20  # Stress only the tests you added or changed
cargo xtask quality                                           # Fail on rustqual findings the change adds or makes worse
python3 scripts/check_changesets.py                           # Check that every changeset will reach a changelog
```

On Linux, every test runs inside bubblewrap 0.5.0 or later, which needs
unprivileged user namespaces: install it first (`sudo apt install bubblewrap`)
and see [Test sandbox](test-sandbox.md).

If the workspace build fails with `Permission denied (os error 13)` from
`protoc-bin-vendored-linux-x86_64`, the cargo registry is on a noexec mount, so
`a2a-pb`'s vendored protoc binary can't run. Prefix cargo commands with
`PROTOC=/usr/bin/protoc` to use the system protoc instead.

**Build one set of features.** Cargo resolves features for the packages and
targets a command names, and compiles a separate copy of every crate whose
features differ. These commands share one copy: `cargo build --workspace
--all-targets`, `cargo xtask test` and `cargo nextest run --workspace`. Plain
`cargo build --workspace` leaves out the features that dev-dependencies enable,
and each `-p <pkg>` selection resolves its own set, so either can recompile a
hundred or more crates in a tree where everything is already built. Select
tests with a filter instead:

```sh
cargo nextest run --workspace -E 'package(=harnx-serve) & test(/session/)'
```

To refresh only the binaries, use `cargo build --workspace --bins --examples`;
`--examples` is what enables the dev-dependency features. `-p` can still be
quicker while you repeat one crate's tests after edits to a crate that most of
the workspace depends on, because it skips building the dependents' tests.

**Reuse local passes.** Run `cargo xtask test` after the workspace build, even
when you expect no affected packages. It applies the same selection as
`cargo xtask affected` and supports the same `--base <rev>` override. It
reports the affected, cached and remaining package counts, then runs nextest
once for the remaining packages. An empty selection skips nextest.

The last successful run lives in the Cargo target directory under
`xtask/test-v1.json`. The runner hashes the files that differ from the base,
including untracked files, and applies the dependency and test rules below
to edits since that run. Staging or committing unchanged content keeps the
cache useful. Changing the base commit, checkout, tool versions, sandbox mode,
Cargo manifests or lockfile makes the runner retest the affected selection.
Failed runs record no new passes. If files change during testing, rerun the
command on the new tree.

Use `cargo xtask test --force` to refresh every affected package, including
after changes outside the checkout such as installing a different broker.
For a specific test, a flake investigation or a custom nextest profile, run
nextest directly. Direct runs and CI ignore the cache and never populate it.

**Inspect the selection.** `cargo xtask affected` diffs
the working tree, uncommitted and untracked files included, against its merge
base with `origin/HEAD` (or `--base <rev>`) and prints `-p` arguments for every
package whose tests the change can break, or `--workspace` when that is all of
them. It uses guppy's determinator, so a `Cargo.lock` bump selects only the
packages that build the bumped crate. Adding a workspace crate or changing root
`Cargo.toml` selects `--workspace` because no package or path rule in
`.config/affected.toml` owns the root manifest; keeping a new crate free of
`harnx-*` dependencies still scopes later edits inside that crate to itself
and its direct dependents. If it prints nothing, no Rust test is
affected; don't run the bare `cargo nextest run` it would expand to, which
tests everything. It exports the merge base's tracked files to a directory
under `TMPDIR` through a throwaway index, writing nothing under `.git`, so it
runs inside agent sandboxes that keep `.git/worktrees` read-only. Untracked
paths that git could never add, such as the `/dev/null` mounts a sandbox binds
over dotfiles in the checkout, don't count as changes.

Cargo's graph cannot see tests that launch another workspace binary by path,
or read files outside their crate (`packages/`, `example_config/`, an
`include_str!` of a sibling crate's file). Those edges are listed in
`.config/affected.toml`. Adding a test that spawns a sibling binary or reads
such a file means adding its edge there.

**Stress only what you touched.** A full-workspace stress run costs five full
suites and surfaces flakes that predate your change, which then get ignored.
Stress the tests you added or modified instead, and prefer `--stress-count=20`
since a handful of tests is cheap to repeat. This matters most for broker-backed,
tmux/interrupt e2e and other timing-sensitive tests; a pure unit test needs no
stress run. Some flakes only appear under full-suite load, so when a new test
is timing-sensitive, also run it once alongside the rest of its crate.

An exact filter (`-E 'test(=name)'`) needs the test's full module path, e.g.
`nats_session_claim_tests::claim_race_...`, not the bare function name. A bare
name matches zero tests, and a `--stress-count` run over that empty selection
still reports `20/20 iterations passed` — a false green. Check the
`Starting N tests across M binaries` line before trusting a filtered run.

Substring and regex matches are spelled `test(~name)` and `test(/regex/)`.
`~=` and `=~` are not operators for them: the filter matches zero tests and
exits 0 — the same false green as above, so prefer the regex form unless the
filter is exact.

Linux CI uses the same selection on pull requests. macOS and Windows intersect
it with the nextest expression in `.config/ci-platform.filter`:
filesystem/path/permission semantics, processes/signals/stdio, shells and
sandboxes, native credentials, terminal APIs, the embedded VM, and shipped
config/fixture loading. Every OS uses the same `ci` profile's retries, test
groups and timeouts. Portable provider/protocol/state-machine tests run on Linux;
`main` and `merge_group` events run the whole suite on every OS. Mergify's merge
queue tests its batches as ordinary pull requests, so it uses the reduced selection
too: a missing edge or platform suite first fails on `main`.

When adding a test that exercises an OS boundary, keep its package/module in
`.config/ci-platform.filter`, even if it has no explicit `#[cfg]` branch: Rust's
path and process APIs and file-backed fixtures can behave differently themselves.
An affected package with no platform tests may legitimately select no tests.
To inspect or run the platform selection locally:

```sh
cargo nextest list --workspace --profile ci -E "$(cat .config/ci-platform.filter)"
cargo nextest run --workspace --profile ci -E "$(cat .config/ci-platform.filter)"
```

CI skips the build and tests entirely when every changed file is on the
exclusion list in `.github/workflows/ci.yaml` (web, changesets, READMEs,
release workflows), which the first path rule in `.config/affected.toml`
mirrors. A test that starts reading one of those paths must take it off both.

CI compiles each OS once, with `cargo nextest archive --workspace`, and
splits the selected tests between jobs that run them from the archive
without a compiler (`.github/workflows/ci-rust.yaml`; a failure shows under
`<OS> / Test (k/N)`). The test jobs unpack the test binaries and the
workspace bins into the checkout's own `target/debug`, so the usual ways of
finding a sibling binary still work: next to the test's own executable,
through `env!("CARGO_BIN_EXE_...")`, or in `target/debug` under the workspace
root, and `CARGO_TARGET_TMPDIR` (`target/tmp`) exists, empty. Nothing else
from the build directory is there, so a test that reads another file under
`target/` or runs cargo to build something passes locally and fails in CI. Only xtask's tests may run cargo, and the test jobs
fetch crates for them alone; a new test that runs `cargo metadata` needs its
package added to that step's condition.

macOS CI stays on ARM (`macos-latest`), with one test partition on pull requests
to reduce runner provisioning requests; full-suite runs use two partitions.
If a job is cancelled with no steps and `runner_id: 0`, inspect its check-run
annotations (`gh api repos/dobesv/harnx/check-runs/<job-id>/annotations`).
"The job was not acquired by Runner" together with a macOS ARM capacity notice
means runner provisioning failed: GitHub gives up about 15 minutes after it
first tries to start the job. Increasing `timeout-minutes` cannot extend that
wait: it controls job execution, already defaulting to 360 minutes.

`.github/workflows/ci-rerun.yaml` waits longer by queueing the job again. When
a CI run fails and every job that failed is one no runner picked up, it
re-runs the failed jobs, up to six attempts in all, so the `All (<os>)` check
turns red for a moment and then goes back to pending. It leaves the run alone
when a job failed after starting, when someone cancelled the run, and when the
branch has moved on or is gone. It runs from `main`, so a change to it takes
effect only after it merges.

**Use `cargo nextest`, never `cargo test`.** Tests rely on nextest's per-test
process isolation; `cargo test` shares one process and produces spurious
failures. The tmux/interrupt e2e tests guard against this and will panic with a
redirect message if run under `cargo test` (via `harnx_core::require_nextest()`).

FD-redirection tests (e.g., `cli_event_sink.rs` `final_usage_is_standalone`)
use `dup2` to capture stdout/stderr. Under `cargo test`, libtest's own capture
intercepts writes before `dup2` sees them, yielding empty buffers and misleading
test failures.

A test that asserts the exact escape bytes crossterm queues into an in-memory
writer must be `#[cfg(not(windows))]`. On Windows, `queue!` routes a command
through WinAPI — writing nothing to the writer — whenever
`is_ansi_code_supported()` is false: always for mouse capture and the kitty
keyboard flags, and for cursor/terminal commands when the console is not
VT-enabled, which an in-memory `Vec<u8>` never is. The queued bytes are
therefore not observable there; keep the decision logic in portable tests
(see the test module of `crates/harnx-tui/src/terminal.rs`, #2913).

**Do not skip any of these steps or you WILL miss problems**
**Do not ignore clippy warnings.** CI sets `RUSTFLAGS=--deny warnings` and runs `cargo clippy -- -D warnings`, so any warning will fail the build.
**Don't add rustqual findings or make existing ones worse** (see [Code quality gate](quality.md)).
