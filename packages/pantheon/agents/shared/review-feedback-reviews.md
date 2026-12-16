Collect review feedback for a pushed head with the `reviews_*` tools. `reviews_link` opens
the review page, returns its URL plus the repo id, `head_sha` and `generation` the other
tools take, and links the review to this session, so a submitted review arrives as a new
message. Give the user the URL `reviews_link` returned; it's only valid while this worker
runs. A submitted review is current feedback or approval, not PR stability or proof of
delivery. Read its comments, reply with `reviews_reply` and pass the `version` it returns to
`reviews_resolve`, then fix, push a new commit, link the new head and wait on its SHA.
