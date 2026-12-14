# ResultRepeatGuard should account for harnx_agent_session_history_read

**Summary:** Make `ResultRepeatGuard` track the content delivered by history reads so repeated retrieval of archived content across compactions is withheld (never pointed) and counts toward the stop, without blocking reads that deliver new history.

## Issue
https://github.com/dobesv/harnx/issues/3323 (found while analysing #3317).

## Context

`ResultRepeatGuard` withholds large tool results an agent already received and replaces them with a pointer to `harnx_agent_session_history_read`. History reads themselves were excluded from the guard so an agent could follow the pointer as often as it liked and get the same content back every time. Each history read also counted as "other" work, resetting the stop counter, so the guard never ended the turn. In #3317 an iris session made 362 history reads (7.9 MB), 50 of them of the same 69 KB plan, and never stopped.

This change makes the guard fingerprint the history *content actually delivered* (ignoring envelope metadata that drifts between calls), apply the existing epoch ladder to it, withhold repeated retrieval across compactions with a note (never a pointer to another history read), and count withheld repeats toward the existing stop. Reads that deliver new history pass through and still count as progress.

### Goals and Non-Goals
Goals:
- G1: A history read that delivers the same history content again across compactions is detected, following the same epoch ladder as other results: same epoch -> full result; first return after a compaction -> full result plus a history-specific re-read note; later returns -> withheld.
- G2: Withheld history repeats count toward `POINTER_ROUNDS_BEFORE_STOP` the same way pointer re-asks do. The first withholding of a given item counts as other work (resets, like a first pointer); later withholdings of it count as repeats. Three consecutive rounds made only of repeat withholdings and pointer re-asks stop the turn with the existing `RepeatedResults` stop.
- G3: Reads that deliver different history content are never withheld: different pages, grep patterns, call ids, selections, or an open-ended scan that now returns new entries.
- G4: A history result is never answered with a `Pointer` naming another history read (the nesting problem behind the original exclusion, PR #3189).
- G5: `harnx dump session ... --check-loop-detection` (replay) reaches the same verdicts and stop round as the live guard, and still accepts old stored pointers.
- G6: Repeats reached through the existing (unpinned) pointer `read_arguments` form `{index_min, limit: 2, call_id}` are detected even though that output's `scanned_through`/`effective_index_max` drift on every call.

Non-goals:
- No change to the pointer format or `read_arguments` / `search_arguments`.
- No argument-based target keys, page/byte coverage tracking, or mapping history bodies back to the original non-history result's fingerprint.
- No change to `end_round`, the `earlier_results.rs` filter, `ToolRepeatGuard` inputs or decisions, the history tool schema, the budget clamp, or config.
- Tool calls inside `bash` scripts (#3126) stay out of scope. History results under `RESULT_REPEAT_MIN_BYTES` (8 KiB) stay untracked.
- Accepted miss: a repeat whose page end was cut differently by the headroom clamp delivers different content and counts as fresh.

### Decisions and Design
- **D1. Key history reads by delivered envelope minus drifting fields.** `normalize_history_output(&Value)` (in `crates/harnx-core/src/loop_guard/history_read.rs`, shared by live guard and replay) strips only the top-level keys `scanned_through`, `effective_index_max` and `budget` from provider-shaped JSON envelopes (`content[].text` JSON objects), ignoring the redundant `structuredContent` copy and the body-view headroom budget note. Non-JSON outputs (`view: "body"` text) are used as-is. Fingerprint = `history_fingerprint` (`digest::fingerprint_sized_in("harnx-history-read", value)`), domain-separated from ordinary results; 8 KiB eligibility uses the normalized size.
- **D2. Ladder with a history-specific final step and notes.** Same epoch -> `Fresh`. First return after compaction -> full result plus `HISTORY_REREAD_NOTE_PREFIX` (`"[harnx] Same history read as before compaction: "`), strippable by `ToolRepeatGuard` only for history reads. Later -> `ResultVerdict::Withheld(EarlierResult)`, never `Pointer`, producing a JSON marker with `loop_guard: "withheld"`, normalized `sha256`/`bytes`, raw `raw_sha256`/`raw_bytes`, and no `read_arguments`/`search_arguments`. (Deviation recorded in review round 1: withheld markers intentionally omit `earlier_call_id` and `earlier_entry` so following them cannot rebuild nesting.)
- **D3. Stop counting.** `end_round` unchanged. First withholding of an item -> `others` (resets streak). Later withholdings -> `repeat_pointers`. Fresh/re-read/untracked history results -> `others`.
- **D4. Guard digests and replay parity.** `ToolRepeatGuard` keeps receiving the raw (pre-replacement) digest; `ResultRepeatGuard` receives the normalized digest. `stored_content` / `record_stored_pointer` decode both `unchanged` pointers and `withheld` markers (for history reads only), feeding each guard its respective digest. `--check-loop-detection` reports `withheld_history` events and `withheld` / `withheld_bytes` in `ResultStats`.

## Tasks
- [x] **T1:** Track history reads by delivered content in `ResultRepeatGuard`, withheld marker, replay parity (completed)
  - Implemented `harnx_core::loop_guard::history_read`, `ResultRepeatGuard::record_history`, `ResultVerdict::Withheld`, `LoopCheckEventKind::WithheldHistory` / `ResultStats` fields, runtime `note_repeats` handling, and unit/replay/broker-backed runtime tests.
- [x] **T2:** Docs and changeset (completed)
  - Updated `docs/development/runtime.md`, `docs/cli/sessions.md`, `docs/configuration/behavior.md`, and added `.changeset/result-repeat-guard-history-read.md` (`harnx: patch`).
- [x] **T3:** Full verification and optional replay evidence (completed)
  - Full workspace build, fmt, clippy (`-D warnings`), `cargo xtask test`, `cargo xtask quality` (0 added), and `scripts/check_changesets.py` passed. Session replay against the #3317 iris session was not run because the CLI in this sandbox cannot reach that session store.

## Decisions and learnings
- **Why argument target keys and `index_max` pinning were rejected:** `entry_of` returns the `ToolCalls` `log_seq`, so pinning `index_max` in `read_arguments` would cut off the result. Stripping only top-level `scanned_through`, `effective_index_max`, and `budget` from the delivered envelope handles drifting metadata without false positives on newly appended entries or differing selections.
- **Why withheld markers omit `earlier_call_id`/`earlier_entry`:** Review round 1 noted that naming the earlier history call in a withheld marker invites the model to read that call, which wraps it in a new envelope (fresh) and rebuilds pointer nesting one hop removed while resetting the stop streak. Dropping `earlier_call_id` and `earlier_entry` from `withheld_output` and its note honours G4 ("no suggestion to repeat the read").
- **`read_arguments` page composition:** `read_arguments(entry, call_id)` scans from `entry - 1`, so the page includes the call's `tool_calls` row as well as the result row.
- **Headroom clamp interaction:** The history provider clamps a session past its threshold to a 4 KiB floor, which is under `ResultRepeatGuard`'s 8 KiB tracking floor (`Untracked`), so clamped reads stay untracked.
- **Unused normalizer branches removed:** Review round 1 removed `Value::String` and bare-envelope branches from `normalize_history_output` because no runtime emitter produces them.
- **Post-merge replay parity fixes (PR #3478 CodeRabbit findings):**
  - `withheld_bytes` in replay now sums the raw omitted output size (`raw_bytes` from stored markers or `fingerprint_sized(&output).1` on the plain path) to match what the live run left out, while `WithheldHistory` events keep the normalized content size named in the marker note.
  - `history_read::is_harnx_marker` treats a `loop_guard: "withheld"` result from an ordinary (non-history) tool as that tool's own output rather than skipping it, so replay hashes and checks it with `ToolRepeatGuard` just like the live guard.
- **Verification environment:** Running workspace clippy and `xtask quality` on a `noexec` mount requires `PROTOC=/usr/bin/protoc`.
