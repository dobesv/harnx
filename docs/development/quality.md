# Code quality gate

[Documentation](../README.md) · [Contributor guide](README.md)

Understand rustqual findings, suppressions, and cross-file interactions.

### Code quality gate

`cargo xtask quality` runs [rustqual](https://github.com/SaschaOnTour/rustqual)
on the working tree, uncommitted and untracked files included, and on its merge
base with `origin/HEAD` (or `--base <rev>`), and fails on every finding the
change added or made worse. The workspace's thousands of existing findings are
not a to-do list, and the gate ignores them. Findings are matched by file,
category and function rather than by line, and follow a renamed file. "Worse"
means a bigger number on a finding both sides have: a longer function, higher
complexity, deeper nesting, more parameters or more `unwrap`s. A file already
over the length limit may grow; only crossing the limit counts. The module
limit (`srp_module`, 300 lines in production code) leaves comments out of the
count, so deleting comments never clears it: move a cohesive piece of the
module into a sibling one instead. It also stops counting at the first line
whose trimmed text starts with `#[cfg(test)]` (outside block comments), so
keep `#[cfg(test)]` items and test modules after production code or the check
misses what follows.

On a multi-commit branch, a per-task run with `--base HEAD` measures only the
last commit's delta and misses findings earlier commits added — a branch
whose tasks each ran the gate that way reached pre-submit with 120 unmeasured
findings. Measure the whole branch the way CI will, against the merge base
(`cargo xtask quality --base origin/main`).

rustqual is pinned in `xtask/rustqual/Cargo.toml` and its lockfile, so nothing
needs installing; the first run builds it, which takes about a minute. Its
settings live in `rustqual.toml`, and both sides of the comparison use the
working tree's copy, so changing a setting never fails the gate by itself.
`cargo xtask rustqual . --verbose` runs the same binary with the same
settings to show what is behind a finding, and `--suggestions` adds refactoring
hints for logic-plus-calls (`iosp`) violations. Pass `.` (or the workspace
root) rather than a single file or subdirectory: rustqual resolves callers,
tests, and workspace-call names from the files it scans, so a narrow path
produces false `dead_code` / `untested` findings and misclassifies `iosp`
calls. Add `--no-fail` when piping or inspecting non-zero reports.

Fix what the gate reports. When a finding is deliberate, suppress it with a
comment on the line above the item: `// qual:allow(iosp) — <reason>` for a
logic-plus-calls violation, and `// qual:allow(<dimension>, <target>) reason:
"<reason>"` for anything else, where the target names the kind of finding and a
metric target pins its ceiling (`max_function_lines=80`).
`cargo xtask rustqual --explain allow` lists the targets. `// qual:api` and
`// qual:test_helper` mark a function used only from outside its crate or only
from tests, which rustqual otherwise reports as dead code.

Neither marker works on a public type that only tests use so far, such as a
library API that lands before its first caller. The `dead_type` findings go
away, but the marker is reported as stale. Put `#[allow(dead_code)]` on the
type instead, with a comment that says what will use it. Nothing reports that
attribute as stale, so remove it when the first caller lands.

rustqual treats only an exact `#[cfg(test)]` as test code. A module gated with
`#[cfg(all(test, unix))]` is analysed as production code, so its helpers'
`unwrap`s and test-only calls are reported. Write that gate as two attributes,
`#[cfg(test)]` and `#[cfg(unix)]`, which compile the same.

A finding in a file the change never touched can still come from the change.
The repeated-match check (DRY-005, `repeated_match`) groups `match` expressions
by the shape of their arms, whatever the enum and the values, and reports every
member once a group reaches three. A new `A => 0, B => 2, _ => 1` match on one
enum joined two such matches on unrelated enums in test files, and all three
were reported.

The duplicate-fragment check (`dry, fragment`) clusters similar code across
files the same way. A third e2e file repeating the standard
broker/binary/env-guard preamble grew clusters whose other members sat in
`bash_script_mode.rs` and `tool_supervisor.rs`, and the gate reported those
pre-existing pairs as made worse. Suppressing your new copy changes nothing —
the findings live at the other locations. Deduplicate the shared shape into a
helper (the `start_time_server` helper in
`crates/harnx-runtime/tests/it/bash_script_mode.rs` now serves three e2es), or
`qual:allow(dry, fragment)` the pre-existing fragment with a written reason.

The error-handling dimension clusters too. A `fn lock(&self) -> MutexGuard`
helper recovering poison with `.unwrap_or_else(|poisoned| poisoned.into_inner())`,
paired with `.take()` at the call site, joined fourteen pre-existing
`lock()`/`take()` recoveries across `harnx-core`, `harnx-runtime` and
`harnx-serve`, and the gate reported all fifteen findings as added by a change
touching only `crates/harnx-tui/src/terminal.rs` (#2913). Inlining the recovery
at each call site keeps the cluster below the threshold.

The logic-plus-calls check (`iosp`) decides which calls go into this workspace
by name, across all crates and without regard to imports. A new private
`struct Row` in harnx-script made the gate report `RenderedEntry::render` in
the TUI's markdown renderer, which builds ratatui `Row`s, as newly mixing logic
and calls; renaming the struct cleared it. When the gate names a function you
never touched, look for a type you added whose name a dependency's type shares,
and rename yours. To find which new file is responsible, move the files the
change added out of the tree one at a time and rerun the gate; it reads source
only, so the tree need not build.

A method name works the same way as a type name. A test-only `fn len(&self)`
on a cache made every `.len()` call in the workspace count as a call into it,
and the gate reported magic numbers in `RagData::build_hnsw` and an `expect`
in three `serialized_len` functions, none of which the change touched.
Renaming the method to a name no std or dependency type has cleared all six.
Associated-function calls resolve the same way: `Arc::new(...)` (whose bare
`new` matches workspace constructors) and `Arc::clone(...)` can flag an `iosp`
finding and propagate it up the call chain, whereas `.into()` and `.clone()`
avoid those matches (`crates/harnx-review/src/service/snapshot.rs`, `memo.rs`).

`BP-008` ("Clone-heavy conversion", `cargo xtask rustqual --explain BP-008`)
flags struct constructions that `.clone()` many fields from another value.
Implement `From`/`Into` on the target type rather than copying fields by hand or
suppressing `dry, boilerplate`, so new fields added later aren't silently
dropped (`From<ToolResult>` / `From<&ToolResult>` for `ToolOutput` in
`crates/harnx-core/src/session.rs`).

The `Code quality` CI job runs the gate on pull requests and annotates the diff
with what it finds. It is advisory: `.mergify.yml` doesn't require it.
