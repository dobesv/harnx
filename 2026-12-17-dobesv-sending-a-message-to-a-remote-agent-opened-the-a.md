# Fix remote TUI message submission opening agent picker

Resolve harnx issue #3535: Enter should send a message to the connected remote agent rather than open the agent picker.

## Goal
Fix https://github.com/dobesv/harnx/issues/3535. When attached through `harnx -a <agent>@<cluster>`, typing a message and pressing Enter should submit to that remote agent, not open the agent picker.

## Steps
1. Research repository instructions, submission/remote routing code, related issues/PRs and history.
2. Implement fix and regression tests.
3. Run scoped pre-submit checks and final review.
4. Reconcile durable knowledge and deliver approved change.

## Repository Knowledge
`Tui::check_picker_modal` in `crates/harnx-tui/src/input_modal.rs` checked local-only `cfg.agent`; remote setup intentionally clears it and sets `remote_agent`. Sibling modal checks already use `active_agent_ref()`. Historical remote migration 837594e41 (#2385) missed this check; later extraction 0b7bfcc49 retained it. Issue #3535 confirms idle Enter path; busy queuing bypasses it. No conflicting related open work found.

## Implementation and Verification
1. Update submit picker prerequisite to use active local/remote agent identity; add deterministic regression tests covering remote with session, remote without session, and absent agent. Include patch changeset.
2. Run mandated build, fmt, Clippy, affected tests, quality and changeset checks; stress timing-sensitive new tests if any.
3. Aristarchus review; reconcile knowledge if durable; Clio delivery and stability wait.

## Tasks
No separate sub-tasks recorded.

## Decisions and learnings
- **Root cause**: `Config::set_remote_agent` (`crates/harnx-runtime/src/config/agent_ops_split.rs`) clears `cfg.agent = None` and sets `cfg.remote_agent` for both `agent@cluster` and cluster-routed (`NatsRouting::Cluster`) remote agents. While `Tui::resolve_initial_modal` and sibling checks inspect `cfg.active_agent_ref()`, `Tui::check_picker_modal` (`crates/harnx-tui/src/input_modal.rs`) checked `cfg.agent.is_none()`, causing idle Enter submissions to open `AgentPicker` instead of sending to the connected remote agent.
- **Fix**: Updated `Tui::check_picker_modal` to check `cfg.active_agent_ref().is_none()`, aligning the submit gate with `resolve_initial_modal`. Left local-definition-only consumers of `cfg.agent` (`resolve_info_agent_target` and `append_initial_agent_intro`) unchanged.
- **Tests**: Added four deterministic regression tests (`idle_enter_*` in `crates/harnx-tui/src/tests/agent_display.rs`) using `TestEnvironment`, `ENV_LOCK`, `NatsEnvReset`, and invalid broker URLs so tests never touch `__local__`. Three of four new tests failed with `AgentPicker` before the fix and all pass after.
- **Documentation**: Recorded the active remote-agent identity invariant in `docs/development/tui.md` (`### Agent and session pickers`, invariant 6).
- **Verification and review**: Workspace build, formatting, Clippy (`-D warnings`), `cargo xtask test` (6337 passed, 6 skipped), `cargo xtask quality` (0 new or worse findings), changeset validation (`python3 scripts/check_changesets.py`), and final review all passed with zero findings.
