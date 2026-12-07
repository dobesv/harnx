# Reject findings notes older than the review snapshot: work summary

Written at delivery from the session that did the work and the branch diff. No plan was written before the work. It follows the change that moved Aristarchus's review records into script tools.

## Goal

A bot reviewer on the earlier change pointed out that validation accepts a specialist's `findings-<reviewer>` note without tying it to the snapshot it reviewed. When a review is re-planned in the same plan after its inputs change, reviewer names usually stay the same: a group's ID hashes its file IDs, and file IDs hash paths, not contents. A reviewer that isn't run again, or that fails before saving, leaves its old note. An old note with findings fails visibly because its quotes no longer anchor, but an old "reviewed, no findings" record passes. Its files then count as reviewed, and the review can come out complete. The developer asked for the fix after reading that assessment.

## What was done

- `review_save_validation` passes each note's last write time (`updated_at`, else `created_at`) to `review_state.py` along with its body.
- `collect_results` treats a `findings-*` note older than the `review-snapshot` note as unusable. It goes to `invalid-results` with "written before the current review-snapshot; the reviewer must review again", and its assignment counts as missing coverage.
- `review_save_snapshot` leaves the snapshot note alone when its `input_id` is unchanged, so capturing the same snapshot again doesn't make every record look stale.
- `REVIEW.md`, the Aristarchus prompt and a changeset describe the rule.

## Verification

- A Python test covers a stale note, a fresh one, a stale note rewritten after the snapshot, and an unreadable timestamp. With the check disabled, the test fails.
- The jq expressions and string comparison in the script tools were run in BashKit through `harnx call bash`.
- The full pipeline from `docs/development/verification.md`: build, fmt, clippy, affected nextest (5150 passed), quality (no findings added) and changeset check.
- An independent review by Gemini (`gemini-4-hydrogen` via Open Code Review) found one bug, the snapshot comparison described under Decisions, which is fixed.

## Decisions

- **Compare plan-note write times instead of putting the snapshot's `input_id` in each Muse record.** Binding records to `input_id` would change every Muse prompt and the record format. Note timestamps already exist and come from one clock, the plans server. The agent proposed it and the developer approved.
- **Skip rewriting the snapshot note when its `input_id` is unchanged.** Without it, re-running `review_save_snapshot` on an unchanged checkout would mark every finished reviewer stale and force a full re-review. The agent first compared whole note bodies. The independent Gemini review found that the body's `excluded` list grows as the plan and validation tools write request files under `.agent/reviews/`, so the bodies differ even when the reviewed inputs haven't changed. `input_id` hashes everything but `excluded`, and validation already checks the snapshot through it. The agent accepted the finding.
- **Only `findings-*` notes are checked.** Judge `discourse-*` notes aren't validated records, and Aristarchus already treats a missing Judge verdict as a gap. The agent decided.

## Learnings

- The plans server writes RFC 3339 timestamps through chrono with up to nine fractional digits. Python before 3.11 can't parse more than six, so `written_at` trims them.
- A Python test can't run the script tools themselves, because operator `.call` commands have no script evaluation slot. The shell pieces were checked separately through `harnx call bash`.
