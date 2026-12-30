# One feature set for builds and tests: work summary

Written at delivery from the investigation and implementation session and the branch diff; no plan was written before the work.

## Goal

Cargo resolves features for the packages and targets a command names. `cargo build --workspace`, `cargo test --workspace` and each `-p` selection therefore compiled separate copies of most of the workspace, even in a tree where everything was already built. The developer asked for that duplication to go.

## What was done

- `cargo xtask test` runs `cargo nextest run --workspace -E 'package(=a) | package(=b)'` instead of `-p a -p b`. `cargo xtask affected` still prints `-p` arguments, which CI parses.
- `xtask` clears the `CARGO_PKG_*` and `CARGO_MANIFEST_*` variables that `cargo run` sets before it starts any command.
- CI builds its binaries with `--bins --examples`. Naming examples makes Cargo enable the features dev-dependencies ask for, so the test archive reuses the same libraries.
- `AGENTS.md` and the verification and testing guides recommend `--all-targets` builds and `--workspace -E` test selection.

## Verification

Measured on a shared 24-core Linux machine. Unit counts are exact; times vary with load.

| Command | Units recompiled |
| --- | --- |
| `cargo test --no-run -p harnx-serve` after a workspace test build | 267 |
| `cargo test --no-run -p harnx-fs-tools` after a workspace test build | 168 |
| `cargo test --workspace --no-run` after `cargo build --workspace` | 302 |
| `cargo test --workspace --no-run` after `cargo build --workspace --all-targets` | 0 |

Before the environment fix, `cargo xtask test` straight after a full build compiled 77 crates in 75 s, and so did the next `cargo build`. After it, the first compiles only `xtask` and the second nothing.

The build, formatting, Clippy, `cargo xtask test`, the quality gate and the changeset check all passed.

A cold build plus tests took 171 s instead of 239 s, and the same after a one-line edit in `harnx-runtime` 46 s instead of 100 s.

## Decisions

- **Change the commands instead of adopting `cargo-hakari`.** A hakari prototype, with the features of `harnx-telemetry` and `harnx-toolset-server` made uniform, also cut every `-p` selection to 0 units, and it is the only option that fixes hand-typed `-p` commands. It would have enabled both rustls crypto providers, tokio's `test-util` and OpenTelemetry's `testing` in every shipped binary. Two providers with no installed default caused the startup crash in #2103. It also adds a generated crate to keep in sync on dependency bumps. Decided by the agent.
- **Keep `--bins --examples` and the archive as separate CI steps.** A pull request with no affected tests still checks that every crate compiles, without building the tests. Decided by the agent.

## Learnings

- `ring`'s build script reruns when `CARGO_MANIFEST_DIR` or `CARGO_PKG_*` changes, and `cargo run` exports both. Any tool started through `cargo run` that itself runs cargo therefore rebuilds `ring` and everything above it, and so does the next cargo command from a shell.
- Making the two crates' features uniform without hakari changed almost nothing: 267 units for `-p harnx-serve`, as before. The third-party features differ too.
- Plain `cargo build --workspace` omits dev-dependency features. Naming any test or example target enables them for the whole command.
- `-p` can still be quicker while repeating one crate's tests after edits to a crate most of the workspace depends on, because it skips the dependents' tests.
