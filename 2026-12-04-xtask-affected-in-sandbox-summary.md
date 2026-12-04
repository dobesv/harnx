# Run `cargo xtask affected` inside agent sandboxes: work summary

Written at delivery from the session's conversation, its checkpoint commits and diff, a comparison script run over old and new binaries, and an independent review (Gemini through Open Code Review); no plan was written before the work.

## Goal

`cargo xtask affected` checked out the merge base with `git worktree add` and removed it with `git worktree remove`, both of which write under the repository's `.git/worktrees`. Claude Code's and Codex's Bash sandboxes keep that directory read-only, so every run, once per commit in the verification pipeline and again in every subagent, left the sandbox and asked the developer for approval. The command had to run inside the sandbox with exactly the same output, locally, from a linked worktree, and in CI.

## What was done

- A new `xtask/src/export.rs` holds what `affected` and `quality` share: `scratch_dir`, a uniquely named temp directory removed on drop (`tempfile`), and `export_revision`, which writes a revision's tracked files through a throwaway index (`GIT_INDEX_FILE`, `git read-tree`, `git checkout-index --prefix`) and takes a pathspec. `quality` keeps exporting `*.rs`; `affected` exports the whole tracked tree.
- `affected`'s `BaseCheckout` now exports the base into a scratch directory instead of adding a worktree. The pipeline (changed paths, both package graphs, selection) moved into `select_from_checkout` so tests can drive it.
- `changed_paths` ignores untracked paths that are not regular files or symlinks.
- `docs/development/verification.md` no longer tells people to run the command outside the sandbox.

## Verification

- Inside the Claude Code sandbox, the old binary fails (`could not create directory of '.git/worktrees/...': Read-only file system`); the new one prints `-p xtask` for this branch, with no `dangerouslyDisableSandbox` and no approval prompt.
- A throwaway script ran the old and new binaries in a scratch clone over nine scenarios: no changes, a change inside one crate, a new dependency in a crate's `Cargo.toml`, a `Cargo.lock`-only Renovate bump (d823d0d83 against its parent), a manifest-and-lock commit (690b2302d), the `models.yaml` path rule, a `packages/**` test-path rule, a docs-only change and an untracked unowned file. Output was identical in all nine, and run times matched (about 2 s each).
- Durable tests build a small git and cargo fixture workspace and run the whole selection: no change, a source change, a dependency change, a path rule, and the same change from a linked worktree. Further tests cover the export with and without a pathspec, distinct scratch directories, and which paths count as trackable. The trackable test fails, and a real sandboxed run prints `--workspace`, when the filter is disabled.
- The repository pipeline passed: workspace build, `cargo fmt`, Clippy with `-D warnings`, `cargo nextest run $(cargo xtask affected)` (47 tests), a 5× stress run of the 9 new tests, `cargo xtask quality` (0 added or worse, run inside the sandbox) and the changeset check.

## Decisions

- **Export every tracked file of the base, not just what `cargo metadata` reads.** Narrowing to manifests, the lock file, cargo config, the toolchain file and target-discovery files was considered. The agent decided: the whole tree (about 3,300 files) exported as fast as the worktree approach, and the narrow list would go stale whenever cargo or the workspace starts reading another file.
- **Share the export with `quality` through a new `export` module.** Calling `quality::trees` from `affected` or copying the code were the alternatives. The agent decided, following the request to share code where natural, and parameterised it by pathspec.
- **Name scratch directories with `tempfile` instead of `harnx-<label>-<pid>`.** The agent decided after seeing a sandboxed run use PID 4: each sandboxed command has its own PID namespace but they share `TMPDIR`, so two concurrent runs could pick the same directory, and the old `ScratchDir` deleted an existing directory of the same name. This also changes `quality`'s scratch directory.
- **Ignore untracked paths that are not regular files or symlinks.** The agent decided: without it, every sandboxed run selected `--workspace`, which would have defeated the change. A path whose metadata can't be read is kept, on the conservative side.
- **No changeset.** The agent decided: xtask is `publish = false` internal tooling, so there is no user-visible release note.
- **Resolve `dest` and `index` to absolute paths and build `--prefix` as an `OsString`.** Accepted from the independent review: git runs in the repository root and would otherwise resolve relative paths there, and the old `format!` mangled non-UTF-8 paths. The reviewer's relative-`TMPDIR` scenario cannot arise through `scratch_dir`, because `tempfile` already makes its base absolute. The reviewer's trailing-separator check was left out because every caller passes a path without one.

## Learnings

- The Claude Code sandbox binds `/dev/null` over protected dotfiles in the checkout (`.bashrc`, `.gitconfig`, `.idea`, `.mcp.json`, ...). Git lists them as untracked, because the directory entry under each mount is a regular file, while `lstat` reports a character device. Any tool that treats untracked files as changes sees them.
- A fixture cannot reproduce those mounts without privileges. Git skips real FIFOs on its own, so a FIFO-based test passed with or without the filter; the test checks the predicate against `/dev/null` instead.
- The sandbox's seccomp filter refuses `bind` on Unix sockets, so tests that create one fail there with EPERM.
- `git read-tree` and `git checkout-index` with `GIT_INDEX_FILE` write nothing under `.git` and work unchanged from a linked worktree.
- CI runs `cargo xtask affected` on Windows and macOS as well; the new export tests run there on this pull request because it changes xtask. Windows was not checked locally.
