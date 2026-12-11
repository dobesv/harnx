# Reading an Aristarchus review

From the plan URL, call `plans_get_note` with `note_id: review-result` and parse
the JSON body. The verdict and summary are available immediately. Read the
findings on this page and follow its `next` note ID until null. Small reviews
fit in one note. Read the root’s `gaps` as well. If it has a `gaps_next`
ID, follow that separate chain, collecting each page’s `gaps` and following
its `next` until null. The result is published after its continuation notes, so an
interrupted replacement leaves the previous result readable. It lives with the
plan and can be read on a different worker without the review checkout.

Specialists and the three Judges keep their evidence and votes in the same
plan. The [review note contract](agents/shared/review-records.md) describes the
fields, stable finding IDs, note sizes and consensus inputs. Coverage is recorded
by exception. The observed revision helps readers locate the code; recheck a
changed citation and report material uncertainty in the result.

## Finishing an older review

Resume with one active coordinator. Use a separate plan for a concurrent review.
Have Pytheas compare the recorded scope with the current change, including
working-tree edits. Reuse unaffected assessments; recheck materially changed
areas or record them as gaps and mark the result partial.

For legacy plans, read the existing `review-assignments`, `findings-*` and `discourse-*`
notes. Older inline records may have a Markdown JSON fence, explicit coverage
rows or validator-assigned finding IDs. Preserve those IDs when matching votes.
Match old votes using the findings in `compiled-findings` or `final-validation`.
If that note holds a file reference from the previous file-backed implementation,
read its validation JSON on the original worker once to recover the old IDs.
If an ordinary `plans_get_note` read returns a preview, use
`attachments_attachment_read` on the note URL in that preview. Read the needed
sections or bounded byte ranges before matching votes. Reuse valid assessments
and ask a Judge only about findings whose votes are missing or cannot be matched.
Publish the result in the ordinary note format. Unchanged assignments can be recovered from their saved records.
