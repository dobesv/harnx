# Save Aristarchus review records with script tools: work summary

Written at delivery from the session that did the work (the investigation, the implementation, its verification and an independent review), the branch diff and issue #3284. No plan was written before the work.

## Goal

Aristarchus reviews running locally had grown to 10–20 minutes or more, and the user asked where the time goes and how to make them faster. Session logs showed the median review going from 17 minutes (245 reviews, 2026-11-20 to 2026-12-03) to 35 minutes (28 reviews after 2026-12-03), right after pantheon 0.5.2 added the `bash_review_snapshot`, `bash_review_plan` and `bash_review_validate` command templates. Time spent waiting on Pytheas went from a 2-minute median to 13 minutes per review, 42% of wall time. Pytheas was acting as a scribe: it saved tool JSON "unchanged" into plan notes by re-emitting it as tool arguments (median 26 KB, about 38 s per call, up to 84 KB). Aristarchus went from about 23 to 60 rounds per review.

## What was done

Three script tools in `packages/pantheon/script_tools/` save review records themselves, and each returns a compact summary to the model:

- `review_save_snapshot` runs `bash_review_snapshot` and upserts the `review-snapshot` note.
- `review_save_plan` reads the snapshot and group-proposal notes, builds the plan and every group's bundle, and upserts `review-plan` and `review-group-<id>`.
- `review_save_validation` reads the snapshot, plan, assignments and every `findings-*` and `discourse-*` note. It upserts `compiled-findings` (or `final-validation`) and `invalid-results`, and on the final pass it writes the review artifact under `.agent/reviews/`.

Script tools can call other tools, but they run in BashKit's virtual filesystem and can't run Python on the host, so a new command template, `bash_review_record`, runs `review_state.py record-plan-file` or `record-validate-file` on a request file the script writes with `fs_write`. `review_state.py` gained `record_plan`, `record_validate` and `collect_results`. Those split out unusable reviewer records (missing, malformed, wrong reviewer) into `invalid-results` and keep them out of validation instead of failing the whole run.

Aristarchus and Pytheas prompts now use the three tools, tell agents never to copy review JSON, and have Aristarchus capture local snapshots itself instead of sending Pytheas. `packages/pantheon/REVIEW.md` documents the tools, and a changeset covers the user-visible change.

## Verification

- `cargo build --workspace`, `cargo fmt --all` and `cargo clippy --workspace --all-targets -- -D warnings` were clean after rebasing onto main.
- `cargo nextest run $(cargo xtask affected)`: 7294 of 7295 passed. The one failure, `settled_wait_returns_the_final_reply_of_a_long_turn`, is in sub-agent wait code this change doesn't touch, and it passed 20 of 20 in a stress run.
- New and changed tests: the Python suite (45 tests), `review_record_works_from_note_bodies`, `review_save_script_tools_load_and_call_shipped_templates` and `shipped_pantheon_templates_are_valid`.
- `cargo xtask quality` added no findings, and `scripts/check_changesets.py` passed.
- End to end, an agent in a mirrored pantheon package called all three script tools through a real agent turn against a scratch repository, including a run at review scale.
- An independent review by Gemini (`gemini-4-hydrogen` via Open Code Review) found two bugs in `review_state.py`, both fixed below.

## Decisions

- **Script tools gather notes and a command template does the Python work, joined by a request file under `<worktree>/.agent/reviews/`.** Command templates can't call tools and script tools can't run host Python. The template's `data` parameter is capped at 30,000 characters, too small for a snapshot. The agent decided this from those constraints.
- **Notes are upserted: `plans_add_note`, then `plans_update_note --replace-body` when the note exists.** Re-running a phase replaces its record rather than failing. The agent decided.
- **Unusable reviewer records go to an `invalid-results` note and drop out of validation, instead of aborting it.** One bad Muse result should not cost the whole review. The agent decided.
- **Aristarchus captures local and fixed-revision snapshots itself, and Pytheas captures PR snapshots with `include_worktree: false`.** Delegating a snapshot to Pytheas was the round trip that cost the most time. The agent decided.
- **Finding fields used as set and dict keys (`file_id`, `side`, `severity`, `confidence`, `disposition`) must be strings, or the record is invalid.** The Gemini review found that a list there raised `TypeError` and aborted validation. The agent accepted the finding.
- **Request files are named by a digest of their content (`<slug>-plan-input-<digest>.json`).** Bot reviewers on the pull request pointed out that overlapping calls for one plan slug shared a single request file and could process each other's notes. Content naming fixes that without locking. The agent accepted the finding.
- **The final artifact keeps the body of each unusable specialist record; the summary returned to the model does not.** A bot reviewer pointed out that a malformed record's concerns otherwise vanished from the artifact. The agent accepted the finding.
- **`review_save_plan` falls back to directory groups only when the proposals note is absent ("note not found"), and fails on any other read error.** A bot reviewer pointed out that a failed read silently changed the groups. The agent accepted the finding.
- **A PR review with caller-supplied frozen refs keeps the snapshot Aristarchus saved, and nobody re-captures it with live refs.** A bot reviewer found that the prompt asked for both. The agent accepted the finding.
- **Not changed after review:** Judge completeness stays with Aristarchus, as before. Findings notes aren't yet tied to the snapshot they reviewed, which was already true when the model compiled them; that needs the Muse record format to change. Concurrent coordinators on one plan, notes changing mid-read, and a planted symlink at the artifact path are outside how reviews run. A fenced `review-snapshot` note can't occur, because only `review_save_snapshot` writes it. The agent decided these.
- **Deferred: running the Muse phases (2a, 2b, 2c) and the Judges with more overlap.** Running them one after another adds about 12–16 minutes, but that is a separate change. The agent ranked it below copying JSON, and the developer chose to start with the top recommendation.

## Learnings

- `harnx call tool` and `harnx call bash` can't run script tools: operator `.call` commands have no script evaluation slot. Script tools had to be tested through a real agent turn.
- A script tool's inner tool names resolve in the calling agent's package scope, not the script tool's. A root agent calling a pantheon script tool that names a bare `bash_review_snapshot` gets "no such command". Testing needed an agent inside a mirrored pantheon package.
- Command template stdout is capped at `max_output_bytes` in script mode. The script tools pass a large cap and check the JSON with `jq -e`, so a truncated result fails loudly.
- Models often wrap a JSON note in a Markdown code fence, so the note reader tolerates one fence.
- Session logs (`harnx dump session ... --format json`) measured latency more directly than the telemetry store: LLM time per round is each `tool_calls` timestamp minus the previous `tool_results` timestamp.
- Twelve NATS tests failed locally because `.tool-versions` pinned nats-server 2.11.6 while CI ran 2.15.3. #3283 has since bumped `.tool-versions` on main.
