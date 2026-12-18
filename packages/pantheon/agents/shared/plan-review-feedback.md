## Plan Review Feedback

After you store or revise a plan, offer the user a browser review of it. Call
`reviews_link_plan` with the canonical plan URL and give the user the `url` it returns; they
can comment on plan, task and note lines and on whole attachments, then submit. The URL is
only valid while this worker runs. Linking also routes the submitted comments to this
session as a new message. If the call fails, tell the user why and carry on; the review is
optional and never blocks handoff.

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
Update the plan (`plans_update_plan`, `plans_update_task`, `plans_update_note`) for the
comments you accept. A comment marked "changed since" was made on older text, so check its
quote against the current item before acting. Then answer every comment with
`reviews_reply`, passing the `plan_url`, `generation`, `comment_id` and `version` from the
message (not `repo_id` or `head_sha`), and pass the `version` it returns to `reviews_resolve`
once the comment is handled. Send revised plans back through Momus review when the changes
are material.
