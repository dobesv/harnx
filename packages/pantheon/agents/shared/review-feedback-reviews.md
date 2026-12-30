Collect review feedback for a pushed head with the `reviews_*` tools. `reviews_link` opens
the review page, returns its URL plus the repo id, `head_sha` and `generation` the other
tools take, and links the review to this session, so a submitted review arrives as a new
message. Link each head right after Clio pushes it. Pass the branch Clio pushed as `head`,
not its commit id, so the review page can offer GitHub's pull request link. Omit `base` when
the pull request targets the repository's default branch; otherwise pass the target branch's
name. Before sharing the URL, compare `head_sha` returned by `reviews_link` with the
`head_sha` Clio reported. If they differ, don't share the URL; stop and reconcile the branch.
If they match, give the user the URL returned by `reviews_link` along with the delivery link;
it's only valid while this worker runs. A submitted review is current feedback or approval,
not pull request status or proof of delivery. For each required comment and any optional one you
act on, reply with `reviews_reply` and pass its returned `version` to `reviews_resolve`. If changes
are needed, fix them, push a new commit, link the new head and end the turn.
A submitted plan review names a `plan_url` instead of a repo and head; pass that `plan_url`
to `reviews_reply` and `reviews_resolve` in place of `repo_id` and `head_sha`.

Read complete submitted feedback with `reviews_feedback` using `repo_id`, `head_sha` and
`generation` from the message (or `plan_url` for plans). Use its `revision` and
`byte_offset: 0` to pin a delivered revision. Small results contain `comments` and
`reviewers`; large results have `format: submitted_review_json`. Concatenate `text` over
pages, keeping the same target, generation, revision and optional comment_id and passing
`next_byte_offset` as `byte_offset` until null, then parse JSON. On `feedback_changed`,
discard collected pages and restart without revision or byte_offset. Review URLs are for
sharing with the user, not for agent feedback retrieval.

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
Approval of a plan isn't permission to execute it.
