## Review plan notes

For an Aristarchus assignment, use this format even when standalone role instructions
call for prose, a table or an early exit. Always publish the assignment outcome.
All workers use the same plan URL. Read a known note with `plans_get_note(plan, note_id)`.
Write JSON bodies with `plans_add_note(plan, id, body)`. A small review needs one note
per worker and one final result. Keep each body under 8 KiB of serialized UTF-8.
Use short citations (path, symbol or line, and concrete evidence); readers can inspect
the source. Link to the worker note for extended evidence rather than copying it
into the result. If something didn't get reviewed, say what and why.

For complete review reads, use `plans_get_note` with an explicit sufficient
`max_output_bytes` (start with 131072) and `on_overflow: "error"` on every page.
This includes changed-files, roster and evidence pages, `findings-*`, Calliope's
peer reads, all Judges' `discourse-*`, and `review-result`. Validate the returned
note identity and string body before parsing its JSON; follow every captured
`next` and `gaps_next` chain to null before deciding or publishing derived results.
List bodies are first-line discovery previews, never full records; read known IDs
with getters. Retry an output-budget error with sufficient bytes within native
transport limits. A missing required note is a coverage gap; overflow, transport
failure, a tagged preview or malformed document is a read failure, not absence
or empty findings. Stop dependent processing and publication until resolved, or
report the affected coverage as a gap in a partial result; never claim a complete
verdict from incomplete evidence.

When one finding needs extensive evidence, keep its actionable claim and citation
together and link to bounded supporting notes or the original source.

For a larger collection, split at whole findings, votes or assignments. Each note
contains an array and a `next` field holding the next note ID in the same plan, or null.
Write continuation notes from the last towards the first, using fresh IDs for each
revision (for example `result-r2-3`). Publish the named first note last. On retry,
reuse a continuation only if its body matches. Never edit a published continuation.
For an existing first note use `plans_update_note(plan, note_id, replace_body)`.
Readers follow the captured chain to null. A large review has a `review-roster`
root with `notes` (specialist note IDs) and `next` on each page. Read every
listed specialist note and follow its own chain. Continuations repeat the collection key (`files`, `items`, `findings`, `verdicts`,
`notes` or `gaps`) and `next`. Only the root needs the summary and owner. Any long gap
list can use `total_gaps` and `gaps_next` with paged `gaps` entries.
Read by ID; listing all notes or reading
the entire plan to discover its children is unnecessary.

- **Pytheas** writes the `changed-files` root and pages with `files` and `next`.
  Each entry has `path`, `kind`, classification `evidence`, a short `group` ID (`g1`, `g2`, …) and
  optional `instructions` (paths to scoped guidance). Keep group IDs unique within
  the plan and stable on resume. Use an optional `label` for descriptive text.
  Construct task and note IDs only from lowercase ASCII letters, digits and
  hyphens; keep each full ID, including prefixes and suffixes, within 64 characters. Group workers follow the
  chain to null and select their group or the explicit path subset in their task.
- **Specialists** publish `findings-<reviewer>`. Include `reviewer`, `findings`,
  `gaps` and `next`. Use IDs unique to this review, such as `nemesis-2-F1`; keep
  them through citation repairs and voting. Each finding uses `id`, `path` (with an optional line or symbol), `category`,
  `evidence`, `impact` and `fix`. Categories are Blocker, Potential Blocker,
  Non-blocking issue, Potential issue, Nitpick, Suggestion, Highlight and Question. Keep dependency inventories or other
  long domain evidence in pages with `items` and `next`; put the first ID in
  the specialist note’s optional top-level `evidence_note`. Empty findings and gaps mean the assigned
  scope was reviewed and no issue was found. A missing note means coverage is unknown.
- **Judges** Minos, Rhadamanthus and Aeacus independently read every specialist
  finding and publish `discourse-<judge>` with `judge`, `verdicts` and `next`.
  Use `id` for the finding ID, `vote` for `confirm`, `adjust` or `reject`,
  and `reason` for the evidence. Include `category` when adjusting it. Verify the behavior
  in context; correct a moved citation or record uncertainty. A changed line number
  alone does not invalidate another finding or a review. For non-text evidence
  cite its source. Ask for repair or record uncertainty when evidence is inconclusive;
  explain the concrete counter-evidence for a rejection. When reassessing one
  repaired finding, publish the complete vote chain with that decision replaced
  and the other votes preserved. Refer a newly discovered issue to Aristarchus
  for a stable ID and assessment by all three Judges.
- **Aristarchus** publishes `review-result` after synthesis. The root contains
  `verdict` (APPROVE, REQUEST_CHANGES or NEEDS_DISCUSSION), `summary`, `state`
  (complete or partial), `gaps`, `total_findings`, `findings`, and `next`.
  Use `observed_head` for the revision when available. Each continuation has
  `findings` and `next`. Order findings by priority. Include at
  most 25 per page and fewer if necessary to fit the byte budget. Report rejected
  findings in the same array and total. Keep the specialist fields in each final
  entry with the agreed category, `vote` and brief `reason` (use `vote: reject`
  for a consensus rejection or `vote: no_majority` when the Judges split);
  preserve IDs throughout. For many gaps, include `total_gaps` and `gaps_next`
  pointing to a note with `gaps` and `next`. The root can have `findings: []`
  and link directly to the first findings page if space is tight. A reader with just the plan URL
  starts at `review-result` and follows `next` to see all findings. Read gaps
  from that same root and, when present, follow `gaps_next`, then each gap
  page’s `next` until null.
