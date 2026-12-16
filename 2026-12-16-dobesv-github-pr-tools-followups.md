# GitHub Pull Request Tools

**Summary:** Add PR read/write tools (summary, description, files, diffs, statuses, checks, artifacts), wire reviewer/coder agents for remote vs local, clean reviewer sub-agent prompts.

## Summary
Add native pull request tools to the existing `github_pr` toolset server (`crates/harnx-github-pr-tools`). Agents get read access to a PR's summary and description, changed files, diff, commit statuses and check runs, comments and reviews, and PR artifacts including image/video attachments linked from them. Three write tools let an agent update a PR's title/description, post a PR comment, and create or update a PR artifact document (Markdown or HTML). The reviewer prompts change so Aristarchus always reports back to its caller and posts a review on the PR only when the request explicitly asks for that, publishing its full report as a PR artifact when it can and a short linking comment. Coding agents get the read tools so they can retrieve a review or artifact published on the PR.

Why: the `bash_gh_*` YAML tools don't exist in cloud k8s sandboxes, so cloud agents can't read PRs today, and Aristarchus sometimes tries to publish its detailed review to the PR when Atlas or Sisyphus called it as a sub-agent.

## Issue
https://github.com/dobesv/harnx/issues/3509. Prerequisite #3489 was implemented by merged PR #3514 (`c5a5c22da`); that issue is still open only for follow-up gaps and doesn't block this work.

## Context

### Goals and Non-Goals
Goals:
- G1: PR read tools: `get_pull_request` (summary, description, metadata), `list_pull_request_files`, `get_pull_request_diff`, `get_pull_request_checks` (commit statuses and check runs for the head commit), `list_pull_request_comments` (issue comments, reviews, review comments).
- G2: PR artifact read tools: `list_pull_request_artifacts`, `get_pull_request_artifact` (by artifact number, with body), `read_pull_request_artifact_attachment` (an image/video URL found in that artifact's body).
- G3: Write tools: `update_pull_request` (title and/or body), `comment_on_pull_request` (top-level PR comment) and `publish_pull_request_artifact` (create or update a named Markdown or HTML artifact document on the PR). Comments get the existing `coding-agent:v1` attribution footer through the existing middleware script.
- G4: Aristarchus always stores `review-result` and replies to its caller. It also posts the review on the PR when, and only when, the request it received explicitly asks it to post the review on the pull request and it has a PR write tool. With the artifact tool it publishes the full report as a PR artifact (plus a short comment linking it, if it also has the comment tool); with only the comment tool it posts the review as a comment. Its prompts stop using "publish" for writing plan notes.
- G5: Atlas, Sisyphus and Pytheas can read the PR, its comments, its artifacts and their attachments, so a review artifact published to the PR can be found and read.

Non-goals (user decisions):
- No artifact attachment upload (images/videos) and no artifact delete. Attachments, if needed, are uploaded with the `gh` CLI outside these tools. Artifact documents themselves are created and updated by `publish_pull_request_artifact`.
- No tool to open pull requests.
- No environment-variable or server-side gating of write tools. The server registers every tool. Local Pantheon specs don't give reviewers write tools; the cloud deployment keeps separate, hand-maintained agent specs.
- No GraphQL, no webhook receiver, no generic GitHub API passthrough, no replies to review-comment threads (local `bash_gh_pr_reply` keeps that role).

Expected behavior:
- Atlas, in the cloud, asks Aristarchus "review PR #42 against plan X". Aristarchus stores the note and replies with the summary and note URL. Being asked to review a PR is not a request to post, so it doesn't comment even if `github_pr_comment_on_pull_request` is available.
- A cloud review job asks "review https://github.com/o/r/pull/42 and post your review on the pull request". With the artifact and comment tools, Aristarchus stores the note, publishes the full report as the artifact "Aristarchus review" pinned to the reviewed head SHA, posts a short comment with the verdict and a link to the artifact, and replies with summary, note URL, artifact URL and comment URL. A later re-review updates the same artifact, which keeps the earlier report as a prior version. Without PR write tools (local), it states it can't post here and returns the review to the caller.
- Sisyphus calls `github_pr_list_pull_request_artifacts` with `commit_oid: "all"`, sees artifact #3 "Code review", reads it with `github_pr_get_pull_request_artifact`, then fetches a screenshot linked in it with `github_pr_read_pull_request_artifact_attachment`.
- A PR with a 4 MB diff: `get_pull_request_diff` returns a bounded excerpt with `truncated: true` and a hint to pass `paths`; with `paths` it returns just those files.

### Decisions and Design
User decisions: no env-var gating, cloud specs edited by hand; Aristarchus decides from its instructions whether to post to the PR or just reply; writes are title/body update, PR comment and artifact documents, no PR creation; Aristarchus's full review report should go to a PR artifact when possible; artifact attachment (image/video) upload is deferred to `gh`.

Agent choices:
- D1: Extend `harnx-github-pr-tools`. Rejected: more `bash_gh_*` YAML (absent in cloud sandboxes), a new crate (duplicates credentials and transport).
- D2: Keep NATS attestation (`attested()`) for every new tool, like the watch tools; the attachment tool needs the caller to store `cid:media:`. MCP-only callers keep getting `session_unattested`. Attestation and agent grants aren't per-repository authorization: any attested caller can use the server's credential on any repo it can reach. Document this.
- D3: Every tool takes the existing `target_properties` (`pr_url`, or `repo` plus `number` or `branch`), resolved with `pr_ref::resolve`. Raw names are fixed as in G1–G3.
- D4: Output contract. Read tools accept optional `max_output_bytes`: the cap on the serialized JSON tool result, default 131072, maximum 524288 (larger values are rejected with a recoverable error). Handlers build the result, measure its serialized size, and shrink it to fit: text fields (diff, bodies, check summaries) are cut on UTF-8 boundaries with head/tail truncation; lists drop trailing items. Any result that isn't complete carries `complete: false` plus what was omitted (`truncated` text flags, `omitted_items`, or `incomplete_reason` such as `page_cap` or `upstream_omitted`). The minimum accepted `max_output_bytes` is 4096; if even the minimal result can't fit, return recoverable `output_budget_too_small`.
- D5: Diff. `get_pull_request_diff` takes optional `paths` (repository-relative). Without `paths` it fetches `application/vnd.github.diff` with a raised `max_body_bytes` (8 MiB). If `paths` is given, or GitHub returns 406, or the body overflows, it assembles per-file patches from `GET /pulls/{n}/files` and sets `source: "files_api"`; files whose patch GitHub omitted are listed in `files_without_patch` and make the result `complete: false`.
- D6: Files. `list_pull_request_files` returns per file `filename`, `status`, `additions`, `deletions`, `changes`, `previous_filename` (no patch), plus D4 flags (GitHub caps at 3000 files).
- D7: Checks. `get_pull_request_checks` resolves the head SHA (or optional `ref`) and returns `sha`, combined `status`, `check_runs[]` and counts by conclusion.
- D8: Comments. `list_pull_request_comments` merges issue comments, reviews and review comments sorted by `created_at`; each item has `kind`, `id`, `author`, `created_at`, `html_url`, bounded `body`. Optional `since` (ISO 8601).
- D9: Artifacts, number-only lookup. `list_pull_request_artifacts` takes optional `commit_oid` (`current` default, SHA, or `all`) and returns metadata per artifact without bodies, plus D4 flags. `get_pull_request_artifact` takes `artifact_number` and optional `body_offset` (default 0) and returns the body slice starting at `body_offset`, `next_body_offset`, plus `body_sha256`. Continuation calls (`body_offset > 0`) pass `expected_body_sha256` and return `artifact_changed` on mismatch. Both send `X-GitHub-Api-Version: 2026-03-10`. 404 on list -> `artifacts_unavailable`; 404 on single artifact -> `artifact_not_found`.
- D10: Attachments. `read_pull_request_artifact_attachment` validates `url` appears in the artifact's body and is `https://<web origin>/user-attachments/assets/<id>`. Web origin defaults to `https://github.com` when the API base is `https://api.github.com`; otherwise configured via `--github-web-url` / `HARNX_GITHUB_WEB_URL`. Separate bounded HTTP download: HTTPS only, bearer only on web origin, at most 5 redirects to web origin or `*.githubusercontent.com` without credentials on cross-origin hops, 5 MiB cap. Stores in `harnx_attachments`; images (`image/png|jpeg|gif|webp`) return a `resource_link`, while MP4/QuickTime/WebM/SVG return JSON metadata only.
- D11: Writes. `update_pull_request` (`PATCH /repos/{o}/{r}/pulls/{n}`), `comment_on_pull_request` (`POST /repos/{o}/{r}/issues/{n}/comments`). Non-read-only, non-idempotent; no retry after ambiguous failure.
- D11a: Artifact publishing. `publish_pull_request_artifact` validates name (1–231 chars, letters/digits/combining marks/spaces/`.`/`-`/`_`, not all ASCII digits), non-blank/no-NUL body, and <=262,144 JSON-encoded bytes before sending `PUT /repos/{o}/{r}/pulls/{n}/artifacts/{name}` with `X-GitHub-Api-Version: 2026-03-10` and `{type, body, commit_oid?}`. Maps 404/409/422/429 to `artifacts_unavailable`, `artifact_conflict`, `invalid_artifact_input`, `rate_limited`.
- D11b: Credentials for artifact writes need `pull-requests: write`.
- D12: Attribution. Add `github-pr-attribution` middleware in `packages/pantheon/tool_servers/github_pr.yaml` matching `^(?:pantheon__)?github_pr_comment_on_pull_request$`, reusing `middleware/github-attribution.py` without modifying `bash.yaml`.
- D13: Local tool grants: `aristarchus`, `sisyphus`, `pytheas` get the 8 read tools; `atlas` gets the 8 read tools plus `comment_on_pull_request` and `update_pull_request`; Muses, Judges, `argus`, `momus`, implementers, and `coder.md` unchanged.
- D14: Aristarchus prompt: always store `review-result` and reply to caller; post to PR only on explicit request when write tools are available. Flow diagram: [Aristarchus review delivery flow](visual-5bc0d84eb6d03dc6448413c9f0ad540e7b9a65d4b10cbbe9c138bcc73f2786c7.html).
- D15: Coding-agent guidance: `atlas.md` branches PR feedback reads/comments/replies on registered tools; `pytheas.md` branches PR lookups on `github_pr_get_pull_request` while preserving `issue-tracker-lookup.md` for other agents; Atlas, Sisyphus, and Pytheas get artifact-reading guidance.

## Tasks
- [x] **T1: PR read tools and shared output helpers** (`completed`, assignee: `pantheon/hephaestus`)
  Implemented `get_pull_request`, `list_pull_request_files`, `get_pull_request_diff`, `get_pull_request_checks`, and `list_pull_request_comments` with shared `output.rs` (D4) and `rest.rs`/`ToolDeps::target` helpers, tests, and docs.
- [x] **T2: PR artifact read tools** (`completed`, assignee: `pantheon/hephaestus`)
  Implemented `list_pull_request_artifacts`, `get_pull_request_artifact`, and `read_pull_request_artifact_attachment` with `download.rs`, `artifacts.rs`, `artifacts/attachment.rs`, `--github-web-url` / `HARNX_GITHUB_WEB_URL`, tests (167/167 nextest), clippy/fmt clean.
- [x] **T3: PR write tools (title/body, comment, artifact publish) and attribution** (`completed`, assignee: `pantheon/hephaestus`)
  Implemented `update_pull_request`, `comment_on_pull_request`, `publish_pull_request_artifact`, `github-pr-attribution` middleware in `packages/pantheon/tool_servers/github_pr.yaml`, tests, and docs.
- [x] **T4: Agent prompts, tool grants and changeset** (`completed`, assignee: `pantheon/hephaestus`)
  Updated `aristarchus`, `atlas`, `sisyphus`, `pytheas`, `zosimus`, shared prompt fragments, prompt rendering tests, and `.changeset/github-pr-agent-tools.md`.

## Decisions and learnings

### External API & Repository Reconnaissance
- GitHub PR artifacts are in public preview (2026-12-15), REST-only under `/repos/{o}/{r}/pulls/{n}/artifacts` with `X-GitHub-Api-Version: 2026-03-10`. List takes `commit_oid=current|<sha>|all`; GET takes numeric `number` and returns `{artifact, versions[], has_next_page}`; PUT upserts by `{name}` with immutable `type` (`generic` or `embedded_html`).
- `harnx-github-pr-tools` (added in PR #3514 for #3489) runs over NATS with `attested()` session checks, `Github::with_credential`, and `harnx_blob_store` (`harnx_attachments` JetStream object store).
- `packages/pantheon/tool_servers/bash.yaml` is pinned against `packages/coding/tool_servers/bash.yaml` by `tool_servers_split.rs`, and same-named middleware entries replace earlier ones, so adding a distinct `github-pr-attribution` entry in `packages/pantheon/tool_servers/github_pr.yaml` avoids breaking split tests and clobbering `bash_gh_*` attribution.

### Implementation & Verification Findings
- **T1 (`output.rs`, `rest.rs`, `read/*.rs`)**: Added `minimal_len` and `fit_two_lists` in `output.rs` so multi-list responses (`get_pull_request_checks`) reserve the secondary list's keys/flags before fitting the primary list. Capped comment sources always set `complete: false` / `incomplete_reason: "page_cap"`, falling back to the source's last item time for `next_since` when all read items fit.
- **T2 (`download.rs`, `artifacts.rs`, `artifacts/attachment.rs`)**: Re-reads the artifact before URL validation so unreferenced/invalid URLs trigger zero download requests (`attachment_not_in_artifact`). Verified with a fake transport that hop 0 carries bearer auth only to the web origin while redirects to `*.githubusercontent.com` strip credentials; `ftyp` sniffing restricts to MP4/QuickTime brands so AVIF/HEIC/M4A remain `octet-stream`.
- **T3 (`pr_write.rs`, `pr_write/checks.rs`)**: Pre-request checks validate artifact names (`unicode-general-category`), blank/NUL bodies, JSON-encoded byte caps (262,144 bytes), and `commit_oid` hex format. `comment_on_pull_request` performs a `GET pulls/{n}` preflight so issue numbers fail with `pr_not_accessible` without posting.
- **Post-review fixes (`d45681a3c`)**:
  - `media_url` hashes the data URL via `cid_for_data_url_with_session`, stores with `put_media_with_chunk_limit`, and refreshes activity; integration tests hydrate via `hydrate_attachment_refs`.
  - `list_pull_request_comments` computes `next_since` from kept items only (`read/continuation.rs`), advancing to the next second with `same_second_skipped` when all kept items share the first omitted item's second.
  - `paths: []`/blank paths and invalid Git refnames fail pre-request with `invalid_request`.
  - `aristarchus.md`, `atlas.md`, and `sisyphus.md` updated to handle unknown write outcomes without retrying, remove `gh pr` commands when native read tools are registered on Atlas, and clarify Sisyphus artifact guidance.
- **CodeRabbit review & follow-up fixes in PR #3516 (`da65c3dfa`)**:
  - `artifacts.rs` `fit_body`: computes the reported minimum `max_output_bytes` by measuring the real smallest page (widest offset plus JSON-escaped first character, capped at full body size) so a retry at the reported minimum succeeds even for `\uXXXX`-escaped control chars.
  - `read/checks.rs`: resolves non-SHA `ref` values once via `GET repos/{o}/{r}/commits/{ref}` (`Accept: application/vnd.github.sha`, validating 40/64-hex SHA and lowercasing it) so status and check-run queries hit the same commit; sets `complete: false` with `incomplete_reason: "summary_cap"` (outranked by `output_budget` and `page_cap`) when check-run summaries are cut to 2 KiB.
  - `read/comments.rs`: when a capped source's 1,000-item read holds only items created before `since` (older comments edited since then), marks `complete: false` (`page_cap`) without advancing `next_since` from that source.
  - `read/diff.rs`: renders pure renames (`status: renamed`, `changes: 0`, no patch) as `rename from`/`rename to` records counted in `files_included`, and quotes paths containing control characters, `"`, or `\` in Git-style headers.
  - `pr_write.rs` & prompts/docs: 3xx write redirects are treated as `github_unavailable` (unclear outcome, not "nothing was changed"), while 403/404/422/4xx remain definite refusals (`github_request_failed` / `pr_not_accessible`). `atlas.md` and `pytheas.md` gate each PR lookup capability independently, add `summary_cap`/`upstream_omitted`/`page_cap` incomplete-result guidance (with paginated `gh api` fallback when `bash_exec` is registered), and `shared/pr-artifacts.md` uses `artifact_number`.
  - **Documentation reconciliation**: Updated `docs/github-pr-tools.md` and `packages/pantheon/README.md`.
- **Follow-ups branch (`dobesv/github-pr-tools-followups`, off `da65c3dfa`)**:
  - `read/comments.rs`: `merge` tracks `stalled` when any capped non-review source has only items before `since`; `list_comments` withholds `next_since` completely whenever `stalled` is true (even when another source is cut for budget), preventing the cursor from skipping the stalled source's unread items. Covered by `a_stalled_source_keeps_a_budget_cut_from_moving_the_cursor` and documented in `docs/github-pr-tools.md`.
  - `pr_write.rs`: `rejected` takes `GithubResponse`, quotes a bounded `Location` target (` redirecting to …`, up to 300 chars) on 3xx responses, notes the repository may have been renamed or transferred, and updates the module doc to include redirects among unclear failures. Covered by `a_redirect_target_is_quoted_bounded` and `a_redirected_write_names_its_target`.
  - `output.rs` & `read/checks.rs`: `output::mark_incomplete_after_fit` checks that `summary_cap` doesn't exceed `output_budget`'s reserved width and rechecks the serialized result against `budget`. Covered by `a_summary_capped_result_fits_its_budget_to_the_byte`.
  - `tests/it/nats/pr_read.rs` & `artifacts.rs`: added `an_uppercase_sha_from_a_ref_lookup_is_lowercased` and table-driven `the_minimum_from_the_start_fits_the_first_character` (`\u{1}` and `"€"`). Added `.changeset/github-pr-tools-followups.md` (`harnx: patch`).

### Review & Verification Outcome
- Aristarchus approved PR #3516 (`da65c3dfa`) and approved the follow-ups commit (`eaba3ec86dacd0398887da415d28e9eb524719e7`).
- Checks on `eaba3ec86dacd0398887da415d28e9eb524719e7`: `cargo fmt --all --check`, workspace `clippy --all-targets -D warnings`, `python3 scripts/check_changesets.py`, `cargo xtask quality` (0 added), and `cargo nextest run -p harnx-github-pr-tools` (202/202) all pass.
- Remaining deferred items outside this follow-up: live preview API verification and private-repo attachment token check (documented as unverified in `docs/github-pr-tools.md`), TLS transport tests, resolved-IP SSRF guard on downloads, and non-404 preflight test coverage.
