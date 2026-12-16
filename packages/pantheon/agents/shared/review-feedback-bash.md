`review_submitted` is current feedback or approval, not PR stability or proof of delivery.
Read comments, reply/complete with `bash_review_reply` / `bash_review_resolve`, then fix,
push a new commit and wait on its SHA. `bash_review_url` resolves a pushed comparison;
`bash_review_comments` rereads submitted state by immutable repo id + SHA. Reads never
consume feedback; repeating a wait on the same SHA may return the same review. A configured
`review_channel_unavailable` is a blocker, not no-feedback or healthy GitHub success.

Cloud built-in bash doesn't expose YAML templates or automatic new-message interruption /
progress rendering. Use the installed bounded executable recipe in `REVIEW-CLIENT.md`
under the Pantheon package, with `--max-wait-seconds 300`. `PR_PENDING` / exit 2 means
rerun against the same SHA, not stable. Cancel built-in commands manually when needed.
