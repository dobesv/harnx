# Inspecting and controlling sessions

[Documentation](../README.md) · [Command-Line Guide](../command-line-guide.md)

Inspect, dump, delete, compact, or answer interactions in a session.

## Inspect and Dump Sessions

### `harnx info session <agent-name> <session-id> [--format text|yaml|json]`

Prints saved session metadata only to stdout.

> **Behavior Change:** `harnx info session` no longer prints the transcript. It outputs session metadata only. To dump the transcript like earlier versions did, use `harnx dump session <agent-name> <session-id> --format yaml`.

Options:
- `--format text` (default): Prints human-readable session summary metadata (model, title, token usage, turns, settings) matching TUI `.info session`.
- `--format yaml`: Prints the full `SessionMetadata` record as a single YAML document (includes `variables` and config overrides).
- `--format json`: Prints the full `SessionMetadata` record as a single JSON object.

This command does not output transcript entries, does not include the system prompt, and does not launch MCP servers.

### `harnx dump session <agent-name> <session-id> [--format text|yaml|json] [--follow | --check-loop-detection | --before-compaction <SEQ|N back>]`

Dumps the session transcript (history).

Formats:
- `--format text` (default): Syntax-highlighted, human-readable output matching one-shot `harnx prompt` rendering. Reconstructs messages and tool calls/results into clean terminal output. Compacted sessions start with a `Compaction <seq>` header and summary, then kept messages once and later activity. The header prints the exact command to open earlier history. Archived messages stay out of the default view.
- `--format yaml`: Prints all durable transcript entries as `---`-separated `SessionLogEntry` YAML documents (includes messages, tool calls, tool results, and control entries).
- `--format json`: Prints transcript entries as **JSONL** (JSON Lines) with exactly one `SessionLogEntry` JSON object per line. This is NOT a single JSON array `[...]` — each line is an independent JSON object, making it streamable and directly parseable with `jq -c` or line-by-line scripts without loading the entire transcript into memory at once.

Text output keeps the existing terminal channels: markers and streamed text use stdout; user messages, tool output, and final replies use stderr. To save the complete text transcript, redirect both streams:

```sh
harnx dump session plain history --before-compaction "1 back" > history.txt 2>&1
```

Earlier history with `--before-compaction`:
- `--before-compaction 15`: Prints the view immediately before the compaction at physical log sequence 15. It starts with the previous compaction's marker and summary, if any, then the messages archived by compaction 15, including originals of messages later kept.
- `--before-compaction "1 back"`: Opens the latest compaction's archive. `"2 back"` opens the next older archive, and so on. Quote the whole value. Relative counts follow the current view's compaction ancestry, ignoring branches removed by edits or rewinds.
- Each marker prints a copyable command for the same agent and session, with an exact sequence number. Keep following these commands until the view has no marker and starts at the first message. Hints preserve explicit `agent@cluster` selectors and quote shell-sensitive names.
- Browsing is read-only: it doesn't change the session or restore archived messages to model context. Later edits or rewinds don't change a historical view; an exact sequence can still open a compaction removed from the current view while it remains in the log.
- Sequence numbers and relative counts must be positive. Unknown sequences, non-compaction sequences, and counts beyond the available history fail with an error.
- This flag supports **text only**. `--format json` and `--format yaml` are rejected with it; without the flag, their existing full-log exports are unchanged. `--follow` and `--check-loop-detection` cannot be combined with `--before-compaction`.
- Replayed summary notices strip terminal control characters except newlines and tabs, as in the default text dump. Stored summaries and structured exports are unchanged.

For a session with compactions at 5 and 15, the default header is:

```text
── Compaction 15: harnx dump session plain history --before-compaction 15 ──
```

Running that command shows the archived window with this earlier header:

```text
── Compaction 5: harnx dump session plain history --before-compaction 5 ──
```

Running the second command reaches the first window, with no compaction header.

Live tail with `--follow`:
- `--follow`: Runs a `tail -f`-style live follow mode. Replays existing history, then listens for newly committed durable entries and streams them until interrupted with `Ctrl-C`.
- Read-only observation: `--follow` observes the session stream and does not interrupt, cancel, or modify the running session or agent.

Loop check with `--check-loop-detection`:
- `--check-loop-detection`: Prints no transcript. Replays the session's tool calls through harnx's loop protection (see [Loop Detection](../configuration/behavior.md#loop-detection)) and reports each call that would have got a note, been refused, or ended the turn. Before comparing results, the replay removes the notes harnx added to them and ignores the results of calls harnx refused or stopped, so it works on a session recorded with loop protection on as well as one recorded without it. The replay starts counting identical calls again at each user message, compaction and turn end, the points where the live guard starts over. It keeps the record of [results repeated across compactions](../configuration/behavior.md#results-repeated-across-compactions) through a compaction, as the live guard does, and reports each large result that would have come back with a note, as a pointer, or as a withheld history read, and each turn that would have ended for asking only for such results. It also checks each saved reply's answer and reasoning against the [repeated-output rule](../configuration/behavior.md#repeated-output) and reports each reply the rule would have stopped.
- `--format text` (default): One line per event: the log sequence number of the entry that requested the call, the time in UTC (`-` when the log has none), what happened (`note`, `refused`, `repeated result`, `pointer`, `withheld history` or `turn stopped`), the tool, its arguments cut to 120 characters, and how many identical calls the guard counted or, for a repeated result, how large it was. Each reply the repeated-output rule would have stopped gets a line too, with the sequence number and time of the entry that holds the reply, then the channel, the repeated text cut to 120 characters, its length, and the character at which the repeat was found. Three summary lines follow, then the limits the text output states.

  ```
  ...
  seq 158 2026-09-30 04:38:31 note: fs_read {"offset":70,"limit":70,"path":"crates/harnx-tui/src/subagent_sessions.rs"} (4 identical)
  seq 162 2026-09-30 04:38:36 refused: fs_read {"limit":70,"offset":70,"path":"crates/harnx-tui/src/subagent_sessions.rs"} (4 identical)
  seq 164 2026-09-30 04:38:38 note: fs_read {"offset":140,"limit":30,"path":"crates/harnx-tui/src/subagent_sessions.rs"} (3 identical)
  seq 166 2026-09-30 04:38:40 refused: fs_read {"offset":70,"path":"crates/harnx-tui/src/subagent_sessions.rs","limit":70} (4 identical)
  seq 168 2026-09-30 04:38:42 turn stopped: fs_read {"path":"crates/harnx-tui/src/subagent_sessions.rs","offset":70,"limit":70} (4 identical)
  seq 171 2026-09-30 04:39:02 repeated answer: "the " (unit of 4 chars, caught at char 2048)
  seq 239 2026-11-19 20:00:42 pointer: attachments_attachment_read {"url":"cid:plan:pantheon%2Faristarchus/av9Opw/review/notes/findings"} (11.8KB already sent)
  683 tool calls: 14 notes, 2 refusals, 1 stops.
  49 large results over 6 compactions: 22 repeated from before a compaction (614.8KB), 9 of them as pointers (172.9KB left out), 0 withheld history reads (0B left out), 0 changed, 1 no-progress stops.
  1 repeated outputs (1 answer, 0 thinking).
  Replay limits: after a refusal the real session may have run the call and gone on, so later events may differ from a live run; after a stop the replay skips to the next turn; a response stopped for repeating itself was never saved, so only saved replies are checked for repeated output; repeated results are judged as if the agent could read earlier results back, and results inside a `bash` script are not seen.
  ```

- `--format json`: Prints one JSON object, not JSONL: `{"tool_calls": <n>, "events": [...], "output_events": [...], "results": {...}}`. Each event has `seq`, `timestamp` (`null` when the log has no time for the call), `kind` (`"note"`, `"refusal"`, `"stop"`, `"repeated_result"`, `"pointer"`, `"withheld_history"` or `"no_progress_stop"`), `tool`, `arguments` and `count`, and the events about a repeated result have its size in `bytes`. `results` counts the large results across the session: `compactions`, `tracked`, `repeated` and `repeated_bytes` (returned in full again after a compaction), `pointers` and `pointer_bytes` (returned as pointers, and the bytes left out), `withheld` and `withheld_bytes` (withheld history reads, and the bytes left out) and `changed` (calls that returned different content than before a compaction). Each output event has `seq`, `timestamp` (`null` when the log has no time for the reply), `channel` (`"answer"` or `"thinking"`), `unit` (the repeated text, cut to 120 characters), `unit_len` and `at_char`. `tool_calls` counts every call in the log, including the calls after a stop that the replay did not decide.
- `--format yaml` and `--follow` are rejected with this flag.

Limits of the replay, in both formats (the text output prints the first three and the two about repeated results; the JSON output states none of them):
- In a session recorded without loop protection, a refusal in the replay did not happen in the real session. The call ran, the model saw its real result and carried on, so events after a refusal can differ from what a live run would have produced.
- After a stop, the replay does not decide the rest of that turn's calls. It picks up again at the next turn.
- A response the output guard stopped was never saved, so the output check sees only saved replies. It finds repeated replies in sessions recorded before the output guard existed or with it turned off.
- With clients that stream reasoning inline in `<think>` tags, such as `openai-compatible` and `llama-server`, the live guard sees a reasoning loop as a repeating answer and reports it as `answer`. The replay splits the saved `<think>` block out of the reply, so it reports the same loop as `thinking`.
- The rules apply whatever `loop_detection` was set to when the session ran.
- Repeated results are judged as if the agent had `harnx_agent_session_history_read`. A live agent without it gets the body with a note every time, never a pointer or the stop that follows pointers.
- A tool call made inside a `bash` script is not a call the guards see, so a source fetched again from a script is not counted.

### `harnx dump attachment <url> [--output <path>]`

Dumps an attachment or plan document to stdout or a file. Supports canonical `cid:media:` (attachments) and `cid:plan:` (rendered plan markdown) URLs.

- **Text MIME types**: Outputs directly to stdout. This applies to `text/*`, `application/json`, `application/xml`, `application/yaml`, `application/toml`, `application/sql`, `application/graphql`, `application/javascript`, and rendered plan markdown.
- **Binary MIME types without `--output`**: Fails with an error message directing you to use `harnx open attachment <url>` or supply `--output <path>`.
- **`--output <path>`**: Writes output bytes directly to the given destination path. This flag uses the long form only; `-f` is reserved for prompt input files.

### `harnx open attachment <url>`

Opens an attachment or plan document in the system default application. Supports `cid:media:` and `cid:plan:` URLs.

- Persists the attachment payload to a uniquely-named temporary file (`harnx-attachment-*.ext`) with a file extension derived from its MIME type.
- Filters unsafe executable extensions (`.bat`, `.cmd`, `.com`, `.exe`, `.vbs`, `.vbe`, `.js`, `.jse`, `.wsf`, `.wsh`, `.scr`, `.ps1`, `.sh`, `.bash`), defaulting them to `.bin`.
- Launches the system default opener in a detached background process so the command returns immediately.

### `harnx list sessions`

Lists available sessions as tab-separated agent names and session IDs, one session per line. `<inline>` identifies sessions without a named agent. For local agents, lists sessions in the local NATS store. When targeting a remote agent via `--agent <remote-agent>`, lists sessions in that remote cluster. (Replaces the deprecated `--list-sessions` flag.)

`--json` prints a JSON array instead. Each entry has `agent`, `session_id`, `title`, `updated_at`, `parent_session_id` and `directory`; a value harnx doesn't have is `null`. `parent_session_id` is set for sub-agent sessions. `directory` is the Git worktree the session last worked in, or its last folder outside Git, and stays `null` until a tool call reports one.

### `harnx delete session <session-id> --agent <agent> --cluster <cluster>`

Deletes the specified agent’s NATS session from the specified cluster. If the agent selector includes `@cluster`, it must match `--cluster`. (Replaces the old `harnx session delete` command.)

Exit status:
- Exits **0** on a completed deletion (`Deleted remote session ...`) or when the session is absent (`Remote session ... not found; nothing to delete.`).
- Exits **1** if deletion fails partway or if the final canonical metadata purge was skipped because the record's revision changed during deletion. The incomplete-deletion error (`Incomplete deletion of remote session '<session>' on cluster '<cluster>' (canonical metadata purge skipped because its revision changed; stream_deleted=..., lease_deleted=..., metadata_keys_deleted=..., attachments_deleted=...)`) is printed to stderr.

### `harnx compact session <agent-name> <session-id> [--timeout <seconds>]`

Submits a manual compaction request for a session and blocks until it completes, streaming progress advisories.

If compaction is already in progress, the command attaches to the existing operation and waits for its outcome.

A local session is compacted by a worker that this command starts and stops. If you interrupt the command or it times out first, you can still prompt the session, and its next worker runs the unfinished compaction before that prompt.

Options:
- `--timeout <seconds>`: Maximum seconds to wait for compaction completion (default: `60`, pass `0` to wait indefinitely).

Exit status:
- Exits **0** on successful compaction.
- Exits **0** when there is nothing to compact (the session does not have enough uncompacted messages or tokens to warrant summarization).
- Exits **nonzero** if compaction fails or the timeout expires.

### `harnx interact list <agent-name> <session-id>`

Lists a session's pending interactions, derived from the durable session log (only interactions listed in the latest `SuspensionReady` manifest). Each is printed with its exact identity — interaction ID, kind, and request sequence — and rendered as text: `a2ui` surfaces use the shared text fallback (headline, inputs with their options and defaults, then the actions), `confirm` interactions show their message. Other kinds state they cannot be answered from the CLI. With nothing pending, prints `No pending interactions.`

### `harnx interact answer <agent-name> <session-id> --id <interaction-id> --action <action> [--request-seq <seq>] [--data KEY=VALUE ... | --data-json <json>] [--note <text>]`

Submits an answer for one pending interaction through the same durable acceptance path as every other frontend (`InteractionResponse` control command over NATS, lease-fenced worker acceptance), bound to the exact interaction ID and request sequence shown by `harnx interact list`. `--request-seq` is optional when the ID matches one pending request and must match exactly otherwise; answering whatever happens to be pending is never implied.

Options:
- `--action <action>`: a declared action name of the surface, or `deny` to dismiss it. `confirm` interactions accept `approve`/`deny`.
- `--data KEY=VALUE` (repeatable): input values keyed by input binding. The key may be bare or a full pointer (`/name=Ada`). A `ChoicePicker` value is a comma-separated list of option values or labels (`choice=Staging,Production`); a `TextField` value is a single string (spaces allowed, quote it for the shell).
- `--data-json <json>`: alternative to `--data` for typed values, e.g. `--data-json '{"choice": ["prod"], "name": "rel-1"}'`. The two flags conflict.
- `--note <text>`: optional operator remark recorded with the answer.

Untouched inputs are answered with their declared defaults (the surface's `dataModel` value, else the kind's empty default). Invalid answers — an undeclared action, an unknown input key, an undeclared option — are rejected with the precise error before anything is journaled.

Exit status:
- Exits **0** when the response is accepted, or when an identical response was already recorded (`Already applied`).
- Exits **1** with the outcome on `stderr` when the answer is invalid (nothing recorded), stale, conflicting, past a completed round, or the worker lost its lease.
- Exits nonzero with an error when the interaction is not pending or the session cannot be reached.

### `harnx surface list <agent-name> <session-id>`

Lists a session's published non-modal surfaces from the durable session log (`ToolResults.user_surfaces`). Each surface is rendered using the shared plain-text fallback (headline, inputs with their options and defaults, followed by available actions) along with its exact identity and resolution state:
- Identity and status: `Surface <id> (published at sequence <seq>, <status>)`
- `<status>` is either `outstanding` or `answered: <action> (first-wins)`.
- If no surfaces have been published, prints `No published surfaces.`
- Includes a command hint showing how to act on the published surface.

### `harnx surface act <agent-name> <session-id> --id <surface-id> [--publish-seq <seq>] --action <action> [--data KEY=VALUE ... | --data-json <json>] [--note <text>]`

Submits an action for a published non-modal surface over the durable acceptance path (`NatsSession::submit_surface_action`). Surfaces do not suspend the turn, so submissions can occur while a turn is active or when the session is idle.

Target resolution:
- Resolves the surface by exact `(surface_id, publish_seq)` identity.
- `--publish-seq` is optional when the surface ID has exactly one publication in the session log; if multiple publications share the same ID, `--publish-seq` is required to avoid ambiguity.

Options:
- `--id <surface-id>`: surface ID to act on, as shown by `harnx surface list`.
- `--publish-seq <seq>`: publication sequence of the surface in the session log.
- `--action <action>`: a declared button action name on the surface. Unlike modal interactions, non-modal surfaces have no dismissal action (`deny` is rejected).
- `--data KEY=VALUE` (repeatable): input values keyed by input binding. A `ChoicePicker` value is a comma-separated list of option values or labels; a `TextField` value is a string.
- `--data-json <json>`: alternative to `--data` for passing a JSON object of typed input values. Conflicts with `--data`.
- `--note <text>`: optional user remark sent as `user_message`. The note provides the model-facing text for `note` and `turn` visibility actions.

Input handling & secrets:
- Untouched inputs use their declared defaults from `dataModel`.
- `TextField` with `variant: obscured` provides visual masking in display renderers only. It is not encrypted. Data passed via `--data` or `--data-json` appears in process argument listings, durable logs, and generated action text. Do not pass secrets through surfaces.

First-wins semantics:
- The first accepted action for `(surface_id, publish_seq)` wins.
- Resubmitting the identical action and data succeeds with exit code 0 (`Already applied`).
- If an identical action and data is resubmitted with a different `--note`, it is still treated as `Already applied`, and the second note is dropped.
- Submitting a different action or data on an answered generation is rejected with outcome `conflicting`.

Exit status:
- Exits **0** when the action is accepted, or when an identical action was already recorded (`Already applied`).
- Exits **1** with the rejection message on `stderr` when rejected (`conflicting`, `unknown_surface`, `undeclared_action`, `invalid_visibility`, `invalid_tool`, `invalid_data`, `unauthorized_tool`, `tool_failed`, `lease_lost`, `append_failed`). `lease_lost` and `append_failed` have uncertain outcomes: a direct tool may have run or the action may already be recorded. Check the session before retrying.
- Exits nonzero with an error when the surface is not published or the session cannot be reached.
