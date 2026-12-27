# Clear stale error banners in the web UI once the session recovers

Issue: dobesv/harnx#3796

# Goal
Web UI error banner (`SendErrorIndicator`) must go away by itself when the condition it reports is over. Issue #3796: banner `HTTP 503: ... session changed after the request was authorized; retry the request` stayed while the session was visibly Running.

# Repository Knowledge
- `ChatProvider` (`web/src/ChatProvider.tsx`) keeps one `errorText`. Set by `onRunFailed`, `onCompactingFailed` and UI actions (`setErrorText` from `PendingContext`). Cleared only by composer submit, HITL decision, or agent/session switch.
- `onRunFailed` has two different origins: `HarnxHttpAgent.handleRunFailure` (client request/stream failed, incl. exhausted snapshot recovery) and server `RUN_ERROR` (`handleTerminalEvent`, `onServerRunError`).
- `RuntimeSessionSubscriber` re-attaches on every `session-updated` wake-up. A 503 comes from the attach POST (`ag_ui_rpc.rs:1038`); the next attach succeeds, nothing clears the banner.
- Trap: idle attaches also emit `RUN_STARTED ... RUN_FINISHED` (`ag_ui_local/stream.rs`, `ag_ui_remote_follow/output.rs`), and usually do not re-emit an earlier `RUN_ERROR`. A failed turn itself causes a wake-up, so clearing server run errors on `RUN_STARTED` would hide genuine failures almost immediately.
- Hydration of an idle session sends only snapshots and CUSTOM events; `*_START` output events mean a turn is really producing output.
- Existing tests in `ChatProviderSnapshotAtomic.test.tsx` require a primary RUN_ERROR diagnostic to survive recovery snapshots.
- Docs: `docs/development/web.md` ("Session status vs the /events wake-up channel"). No related open PRs or issues found; branch is level with origin/main.

# Behavior
| Error origin | Clears by itself when |
| --- | --- |
| Request/stream failure | a later request gets `RUN_STARTED` |
| Server `RUN_ERROR` | a later run produces output (text, reasoning or tool call start); not on idle attach or snapshot |
| Compaction failure | a later compaction starts or completes |
| User action (send, HITL, compact request) | unchanged: user acts again |

A request failure after a RUN_ERROR must not lose the RUN_ERROR: once the connection recovers, the run error shows again. User submit and session switch still clear everything.

# Tasks
### PR 1
1. Implement in `web/src`, with tests, `docs/development/web.md` note and a patch changeset.

(No separate task records were stored.)

## Decisions and learnings
No notes recorded.
