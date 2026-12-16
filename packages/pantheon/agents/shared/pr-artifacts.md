## Reviews and Reports Published on a Pull Request

A review or report published on a pull request is an artifact. Find one with
`github_pr_list_pull_request_artifacts`; it lists artifacts for the current head by default,
so pass `commit_oid: "all"` to include reviews of earlier heads. Read one with
`github_pr_get_pull_request_artifact`, passing the listed artifact's `number` as `artifact_number`
(`number` on these tools names the pull request, not the artifact); when it returns `next_body_offset`, call again with that
as `body_offset` and the first page's `body_sha256` as `expected_body_sha256` until the body
is complete (on `artifact_changed`, start again from offset 0).
Fetch an image or video the artifact links to with
`github_pr_read_pull_request_artifact_attachment`, passing the same `artifact_number` and a URL from its `attachment_urls`.
