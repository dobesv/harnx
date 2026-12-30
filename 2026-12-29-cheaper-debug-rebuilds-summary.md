# Cheaper debug rebuilds: work summary

Written at delivery from the investigation and implementation session and the branch diff; no plan was written before the work.

## Goal

Local builds felt slow, and the developer asked whether upgrading tools, changing the linker, or splitting large binaries into smaller ones that talk over IPC would help. The investigation measured where build time goes on a 24-core Linux machine and this change takes the two smallest wins it found.

## What was done

- `crates/harnx-runtime/build.rs` stamps the git commit only into release-profile builds. Other builds get the literal `dev` and no longer watch any git path, so a commit or branch switch no longer recompiles `harnx-runtime` and the 12 workspace crates that depend on it.
- The root `Cargo.toml` turns debug info off for crates outside the workspace in the dev profile. Workspace crates keep line tables.
- `docs/nats/workers.md` says that debug builds report `dev`, and a patch changeset records the change.

## Verification

- `cargo build --workspace`, `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo xtask test` (whole workspace, because the root manifest changed), `cargo xtask quality` and `scripts/check_changesets.py` all passed.
- Touching the worktree's `HEAD` file before the change rebuilt 22 units in 13.7 s for the binaries alone; after it, `cargo build --workspace` finishes in 0.6 s with nothing rebuilt.
- Running the compiled build script by hand with `PROFILE=release` still prints the commit stamp and the three watched git paths; with `PROFILE=debug` it prints `dev`.

## Decisions

- **Stamp release builds only, instead of moving the stamp into the binaries.** The alternative was a small crate that only the binary packages depend on, with each `main` handing the stamp to the runtime. Decided by the agent after the developer approved "setting it from the binaries, or stamping only release builds". Cargo tracks dependencies per package, not per target, so that crate would still have rebuilt the libraries, unit tests and integration tests of every package with a binary on each commit. The stamp is informational: it appears in the startup banner and in the worker readiness record, which the frontend never compares.
- **Drop debug info for dependencies only, not everywhere.** Decided by the agent. Turning it off everywhere saved a little more (an edit rebuild of 28–38 s against 42 s) but loses file and line in backtrace frames from workspace crates. Split DWARF saved less than either.
- **Keep `rust-lld`.** Decided by the agent from measurements: mold 2.30 linked the same 62 binaries in about 280 s summed against 121–188 s for `rust-lld`, with the same wall time.
- **Feature unification and splitting `harnx-runtime` are deferred** to later pull requests, one at a time. Decided by the developer, who asked for the two small changes first.

## Learnings

- The toolchain already links with `rust-lld` on Linux, and linking is not the bottleneck: each large binary links in 3–8 s. Splitting binaries to talk over IPC would not shorten builds.
- `cargo build --workspace`, `cargo test --workspace` and each `-p` selection resolve different feature sets and share few artifacts. With everything warm, `cargo test --no-run -p harnx-serve` recompiled 285 units in 91 s. `cargo xtask test` selects packages this way.
- A `cargo-hakari` prototype cut that case to 32 units. The rest came from `harnx-telemetry` and `harnx-toolset-server`, the only two workspace crates whose features differ between dependents. The two fixes were not tested together, and `-p harnx-fs-tools` still rebuilt 226 units from proc-macro dependencies.
- `harnx-runtime` is 257k lines, about half of them tests inside `src`. After a one-line edit rustc spends 11–21 s on the library, 37–59 s on its unit-test binary and 30–44 s on `it`, spread across passes whose cost follows crate size.
- The nightly-only parallel front end (`-Zthreads=8`) halves the cold compile of `harnx-runtime`, from 29 s to about 15.5 s.
- A build script that prints no `rerun-if-changed` line is rerun whenever any file in its package changes, so the debug path names `build.rs` as its only input.
- To profile rustc without invalidating Cargo's cache, point `RUSTC` at a wrapper that adds `RUSTC_BOOTSTRAP=1 -Ztime-passes` for one crate. A `cc` wrapper placed first on `PATH` times each link and can swap the linker the same way.
