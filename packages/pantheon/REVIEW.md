# Reading an Aristarchus review

From the plan URL, call `plans_get_note` with `note_id: review-result` and parse
the JSON body. For complete reads, pass an explicit sufficient `max_output_bytes`
(start with 131072) and `on_overflow: "error"` on every getter. Check the returned
note identity and string body before parsing. The verdict and summary are available
immediately. Read the findings on this page and follow its `next` note ID until null.
Read the root’s `gaps` as well. If it has a `gaps_next` ID, follow that separate
chain, collecting each page’s `gaps` and following its `next` until null.
List bodies are discovery previews, not evidence.
A missing required page is a gap; overflow, transport errors, tagged previews and
malformed documents are read failures, not empty findings. Resolve them before
using the result as complete or publishing a derived complete verdict. Small reviews
fit in one note. The result is published after its continuation notes, so an
interrupted replacement leaves the previous result readable. It lives with the
plan and can be read on a different worker without the review checkout.

Specialists and the three Judges keep their evidence and votes in the same
plan. The [review note contract](agents/shared/review-records.md) describes the
fields, stable finding IDs, note sizes and consensus inputs. `review-roster` lists
every `findings-*` note the review expects, including `findings-referrals`.
In a finished review, a listed note that doesn't exist is missing coverage.

A finding's `rev` counts its revisions, and a vote's `rev` says which one the Judge
assessed. Both default to 1 when absent. Each `discourse-<judge>` chain starts with
the newest votes and keeps the older ones as history. To find a Judge's current vote,
follow the chain and take the first vote whose `id` and `rev` both match the finding.
If none matches, that Judge hasn't assessed the current revision. Issues the Judges
found themselves appear as `referrals` in those chains, on any page, and are copied
to `findings-referrals`. Use that copy: corrections and `rev` changes are made only
there. In an unfinished review, some referrals may not have been copied yet.

Coverage is recorded by exception. The observed revision helps readers locate the
code; recheck a changed citation and report material uncertainty in the result.

## Finishing an older review

Resume with one active coordinator. Use a separate plan for a concurrent review.
Have Pytheas compare the recorded scope with the current change, including
working-tree edits. Reuse unaffected assessments; recheck materially changed
areas or record them as gaps and mark the result partial.

For legacy plans, read the existing `review-assignments`, `findings-*` and `discourse-*`
notes. Older inline records may have a Markdown JSON fence, explicit coverage
rows or validator-assigned finding IDs. Preserve those IDs when matching votes.
Records without `rev` match each other as revision 1. A plan without a `review-roster`
names its expected notes in its review tasks. Issues a Judge found may be in another
`findings-*` note that no task or roster names, so list the plan's notes to find it.
Report votes whose finding can't be found as gaps.
Match old votes using the findings in `compiled-findings` or `final-validation`.
If that note holds a file reference from the previous file-backed implementation,
read its validation JSON on the original worker once to recover the old IDs.
If an ordinary discovery read returns a preview, retry the getter with sufficient
bytes and `on_overflow: "error"` for complete processing. For source inspection,
`attachments_attachment_read` on the original note URL can read needed sections or
bounded byte ranges; use explicit sufficient budgets and `on_overflow: "error"`
for each requested selection. A selection is not the whole record. Inspect all
needed evidence before matching votes, and report any unreadable evidence as a gap.
Reuse valid assessments and ask a Judge only about findings whose votes are missing,
stale or cannot be matched. New votes go ahead of the existing chain.
Publish the result in the ordinary note format. Unchanged assignments can be recovered from their saved records.
