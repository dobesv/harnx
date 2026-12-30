## Plan Review Feedback

When presenting a saved plan or revision, invite the user to review it in the browser.
You can also offer a saved draft when it helps the user answer a specific open question. Call
`reviews_link_plan` with the canonical plan URL and give the user the `url` it returns; they
can comment on plan, task and note lines and on whole attachments, then submit. The URL is
only valid while this worker runs. Linking also routes the submitted comments to this
session as a new message. Point the user to the section or choice you want them to check.
If the call fails, tell the user why and ask any outstanding question in chat. Resolve any open
decision that blocks the plan before handing off, whether the user answers in review or in chat.

When a submitted review arrives, each comment lists its item URL, revision, lines and quote.
Feedback over 64 KiB arrives with long bodies and quotes cut short and some comments left
out; read a cut comment in full with `reviews_feedback` before acting. Use the exact
`plan_url`, `generation`, `revision` and `byte_offset: 0` arguments in the message; omit
`comment_id` to read all feedback. Small results contain `comments` and `reviewers`.
Paged results have `format: submitted_review_json`: concatenate `text`, passing the returned
`next_byte_offset` as `byte_offset` with the same target, generation, revision and optional
comment_id until null, then parse the combined JSON. On `feedback_changed`, discard collected
pages and restart without revision or byte_offset. Pages contain stored quotes, not a fresh
plan-item revision check; read the current plan item before acting on an old quote.

If the feedback has `submissions`, each reviewer's standing `verdict` is in `reviewers`. Only
`approve` is an approval. A later `comment` submission leaves an earlier `approve` or
`request_changes` standing. Address `request_changes` first; open comments from an approver are
optional, so you may leave them unanswered. Read each submission's `message` too, since a review
may have no comments. `body: null` means the original comment is still a reviewer's draft; you can
reply and resolve as usual. `unsubmitted_by` names reviewers who had unsent text in the thread
at its last submit. If there are no `submissions`, a reviewer whose `selected` list is empty
approved. An empty comment list or an incomplete page alone is never an approval.
For a plan approval, follow `approval_note` to see whether it's for the current plan; without that
field, the approved version is unknown. In paged results it and `current_plan_version` are
beside `text` on each page, not in the joined JSON.

Record explicit decisions from submitted comments as interview answers. Ask a follow-up
when a comment raises a consequential choice without resolving it. A submission, even
an approval, does not authorize execution.
Apply accepted feedback to the relevant item. A comment marked "changed since" was made on
older text, so check its quote against the current item before acting. Then answer every comment
that isn't optional, and any optional one you act on, with `reviews_reply`, passing the
`plan_url`, `generation`, `comment_id` and `version` from the message (not `repo_id` or
`head_sha`), and pass the `version` it returns to `reviews_resolve` once the comment is handled.
