# Aristarchus review records

Aristarchus retains domain specialists and independent Judges. Three bundled Bash tools
handle review accounting without calling a model or writing shared state. They need
Git and Python 3. Plans store their JSON results; final reports live under
`.agent/reviews/<slug>.md` and `.agent/reviews/<slug>.json`.

`bash_review_snapshot` takes an absolute `worktree`, `base` (default `origin/HEAD`),
`head` (default `HEAD`) and `include_worktree` (default `true`). It resolves the base
to the merge base, freezes commit IDs and inventories the union of committed, staged,
unstaged and untracked paths. Staged content remains a separate version even when a
working-tree edit reverses it. For a PR, pass its head SHA and `include_worktree: false`:
source then comes from Git objects even if the checkout differs. No remote fetch occurs.

Each file has a stable `file_id` and version hashes; the snapshot has an `input_id`.
Deleted paths, tests, dependency files and binary files are retained. Symlinks are
recorded without following their targets. `.agent/reviews/` paths are explicitly
excluded so writing the report does not stale the review.

## Bounded review groups and guidance

`bash_review_plan` accepts `data` or `data_file` just like validation. Its JSON input
contains `snapshot` and optional `groups: [{label, file_ids}]` proposals. Pytheas proposes
semantic relationships; the helper handles the mechanical partition. Duplicate IDs go
to the first proposal, omitted files fall back to directory groups, and unknown IDs are
rejected. No selected file is silently excluded.

Groups contain at most `max_files` (default 10) and `max_context_bytes` (default 64,000)
of UTF-8 unified diffs plus unique guidance text. The staged diff is counted separately
when it differs from the final version. Shared guidance is counted once per group.
These are byte and file-count limits, not model token accounting: metadata, orchestration
prompts, later context retrieval, and global/upstream audit context are additional.
The serialized plan has a separate tool-output cap: multiple valid groups or JSON escaping
can exceed it. Check output truncation notes and recover complete JSON by repeating the
read-only call with a larger `max_output_bytes` or reading its full stdout log. Do not save
an outline or partial JSON as an accounting record. The same applies to snapshots and
validation results.

Each file resolves every ancestor `AGENTS.md` from root to leaf, for its old, new and
staged versions. Historical guidance stays with old code, including deleted files;
it does not override current higher-priority policy. Sources retain full text, path,
version and SHA-256 provenance.
Internal instruction symlinks, including links in target directories, are resolved
within the selected Git or working-tree view with their link chain recorded; external,
cyclic or unreadable instruction sources fail explicitly. A missing candidate is optional;
an existing instruction link with a broken target is an error. Built-in language checklists
are advisory; they never replace user requirements, repository policy or linked-document
research. A sibling's scoped instructions do not apply to other files. Instruction
changes under review cannot exempt themselves from higher-priority review requirements.

The returned plan has a `plan_id`, file metadata, deduplicated `sources`, `groups`, and
`deferred` files that cannot fit individually. Do not truncate guidance to fit a limit.
Use a justified larger budget or retain a partial review. Passing `group_id` with the
same planning input returns just that group's files and applicable sources, for a
`review-group-<group_id>` note. Workers read their bundle instead of every group's
context. Preserve the full plan unchanged as the `review-plan` note and final artifact.

For grouped reviews, include `plan` in the validation request. Assignments have exact
job names and a canonical Muse `domain`, for example:

```json
{"reviewer":"nemesis-<group_id>","domain":"nemesis","group_id":"<group_id>","file_ids":["<ID>"]}
```

Group assignments cannot span groups. Urania and Terpsichore may use `scope: global`
for their change-wide contract passes; Laocoön may use `scope: upstream` for package
audits. These explicit exceptions use compact inventories, peer findings and targeted
context, rather than injecting every diff. They cannot clear deferred coverage. Run
group discovery first, global sweeps next, and Calliope's peer-informed group reviews
last, with no more than eight specialist calls live at once.

Validation rebuilds the plan and rechecks guidance before and after checking findings,
including ignored instruction files that the ordinary Git inventory does not track.
Every file version read during a rebuild must match its captured kind, content hash
and mode. Equal-sized diffs do not establish content identity, including when an edit
lands between the final snapshot capture and the final plan rebuild.
A changed plan or source invalidates the review. Deferred files always keep it partial,
even if a global reviewer reports inspecting them. Older ungrouped records remain
readable, but assignments carrying group/scope metadata require their plan.

## Coverage and findings

`bash_review_validate` takes a `data` string containing one JSON object:

```json
{
  "snapshot": {"...": "complete unchanged review_snapshot result"},
  "assignments": [{"reviewer": "nemesis", "file_ids": ["<file ID>"]}],
  "results": [{"reviewer": "nemesis", "coverage": [], "findings": []}]
}
```

The [shared record contract](agents/shared/review-records.md) defines coverage and
finding fields. Reviewer names identify individual calls, so use `laocoon-1`,
`laocoon-2`, etc. for separate dependency groups. Each applicable domain needs its
own coverage entry; a pass by one specialist does not satisfy another's assignment.
Assignments must cover every selected file. Choosing which domains apply remains
Aristarchus's responsibility.

Inline `data` is limited to 30,000 characters to stay within process environment limits.
For larger reviews, write the same complete object under `.agent/reviews/` and supply
its absolute path as `data_file` instead. Never summarize or truncate review records
to fit the inline input. Exactly one input form must be supplied.

Validation rechecks the snapshot before and after anchoring findings. Changed inputs
produce an error, requiring a fresh snapshot and review. Exact consecutive excerpts
resolve to changed lines on the old, final or staged side. Repeated excerpts need a
valid `start_line` hint. Findings receive deterministic IDs independent of list order;
Judges use these IDs when confirming, adjusting or rejecting them.
Specialists can supply `domain_summary` for package inventories, deployment checklists
and inspection gaps; validation preserves these in `domain_summaries`. Judges return
JSON verdicts keyed by finding ID, following the shared record contract.

The result is `complete` only when every assigned file/domain is reported reviewed,
every selected file is assigned, and all findings have valid records and anchors.
Missing records, explicit skips and unanchored findings produce `partial`; invalid
findings are retained with errors. Tool success alone does not mean the review is
complete or approved. Judge completeness and the substantive verdict remain with
Aristarchus. Empty input has complete accounting, not evidence of substantive review.
Malformed record envelopes and coverage entries are rejected. After an unsuccessful
repair, Aristarchus preserves those raw notes separately and leaves their assignments
missing in the validation input, so other reviewers' results can still be checked.

These checks establish accounting and citation validity, not model diligence or the
truth of a finding. Non-text source and mode-only changes cannot have changed text
excerpts; report those limitations and keep substantive findings for human judgment.
The helpers detect changes when validating; they do not lock or snapshot the live
filesystem. A review that needs stronger isolation should use a dedicated checkout.
Untracked nested Git repositories and dirty submodules require a separate review;
capture fails explicitly instead of treating an opaque directory or a dirty marker as
fully fingerprinted source. Clean submodule pins remain reviewable.

Run the helper's Git-backed behavioral suite with
`python3 packages/pantheon/scripts/test_review_state.py`. The Bash tool crate's
nextest suite also runs it, and tests invoke the shipped tool templates through the
native toolset. See the repository's [required verification](../../docs/development/verification.md).

When reviewing these changes with Open Code Review, explicitly include executable
agent Markdown and changed tests through a custom rule file. OCR's defaults can exclude
both. Check `ocr review --preview` to confirm the actual selection; a clean result only
covers the selected inputs.
