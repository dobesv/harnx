Collect review feedback for a pushed head with the `reviews_*` tools. `reviews_link` opens
the review page, returns its URL plus the repo id, `head_sha` and `generation` the other
tools take, and links the review to this session, so a submitted review arrives as a new
message. Link each head right after Clio pushes it, and give the user the URL `reviews_link`
returned along with the delivery link; it's only valid while this worker runs. A submitted
review is current feedback or approval, not pull request status or proof of delivery. Read
its comments, reply with `reviews_reply` and pass the `version` it returns to
`reviews_resolve`, then fix, push a new commit, link the new head and end the turn.
A submitted plan review names a `plan_url` instead of a repo and head; pass that `plan_url`
to `reviews_reply` and `reviews_resolve` in place of `repo_id` and `head_sha`.
