# Changelog

All notable changes to the `pantheon` agent package will be documented here.
## 0.6.6 (2026-12-29)

### Features

- serve the review tools over MCP on stdio and add a wait command (#3727)
- run harnx in the Orca IDE by standing in for OMP (#3797)
- extend self-compaction to Daedalus, Sisyphus, Coeus and Techne (#3799)
- reopen the harnx session when Orca restarts a terminal (#3801)
- follow a session from another process (#3813)
- add the harnx-review plugin for Claude Code and Codex (#3811)

#### Daedalus, Sisyphus, Coeus and Techne now get context-size notes at 180,000 tokens and can compact their own context with `harnx_agent_session_compact`, as Atlas, Hephaestus, Iris and Pytheas do. Their automatic thresholds rise so that they can reach a natural break after the note: Daedalus from 200,000 to 600,000 tokens, Sisyphus from 200,000 to 300,000, and Coeus and Techne from the global default to 600,000. Longer sessions on these four agents send more context per request.

This targets a loop seen in Daedalus: an automatic compaction in the middle of planning, after which it fetched the same research again and soon compacted once more. These agents now compact at a point they choose, with notes that name the plan notes holding their research, and are told not to reload that research afterwards.

### Fixes

- update assistant-ui (#3753)
- update dependency @ag-ui/client to v1.0.7 (#3755)
- update dependency @assistant-ui/react-markdown to v0.14.29 (#3759)
- update rust crate a2a_lf to v0.4.4 (#3760)
- update rust crate a2a_pb to v0.4.1 (#3763)
- update rust crate a2a_server_lf to v0.6.1 (#3767)
- read plan files through directories opened at startup (#3792)

## 0.6.5 (2026-12-25)

### Features

- plan and deliver work as small sequential pull requests (#3610)
- point plan reads at section lookups and slim note listings (#3608)
- add opt-in ranked search to fs_grep (#3605)
- use Claude Sonnet 5.6 in agent packages and examples (#3716)
- add a file store so harnx-review runs without NATS (#3721)
- Daedalus and Sisyphus plan larger work as a sequence of small pull requests that each merge by themselves. Atlas and Sisyphus deliver one pull request at a time and start the next after the previous one merges.

### Fixes

- keep assistant and checkout details visible in session pickers (#3603)
- drop empty option labels and show script shebangs in call rows (#3614)
- start without keyboard probe support and undo failed setup (#3619)
- return an error for session identities SessionRef refuses (#3620)
- keep unreported token counts unset in usage (#3631)
- keep proxy credentials out of the startup log (#3615)
- keep the attachment thumbnail off the file name (#3650)
- stack sub-agent status cards on narrow screens (#3652)
- keep user-only data out of retained tool results (#3623)
- keep recorded results when a tool round fails (#3625)
- stop credential leaks through redirects and native challenges (#3618)
- count repeated failures whose partial results differ (#3626)
- decode go-keyring values in the Jira auth hook (#3639)
- start middleware helper servers for direct tool calls (#3640)
- refresh the CSRF token when sign-out is rejected (#3642)
- keep a file's header at the top while scrolling its diff (#3648)
- infer tools for Python-shebang scripts in call bash (#3654)
- report why a local session ID reservation failed (#3637)
- keep session/get row IDs the same across reads (#3638)
- report a missing agent as not found (#3661)
- raise replicas on an existing activation stream (#3666)
- show a warning when a lifecycle hook fails to run (#3667)
- measure context against the fallback model after a fallback (#3663)
- say what a broken jq filter expected and where (#3664)
- hold client timeouts to the agent limit the worker resolves (#3665)
- use the widest history grep row that fits (#3668)
- make long diff lines readable in the review UI (#3670)
- open the system editor on Linux when none is configured (#3671)
- keep tracing spans out of the info log (#3673)
- answer 503 for retryable AG-UI actor errors (#3674)
- keep a proven status when a sub-agent wait expires mid-scan (#3677)
- recover workers after the activation stream is recreated (#3678)
- keep sub-agent links when a transcript is rebuilt (#3679)
- log in with a user and password (#3681)
- keep drafts when GitHub rejects the backend credential twice (#3675)
- raise activation stream replicas when a worker starts (#3682)
- keep admission recovery off the worker stack (#3684)
- keep serving cached comparisons when the cache is full (#3685)
- run manual compaction on the local session's worker (#3687)
- tell scripts when a tool needs approval or user input (#3688)
- report a first interaction answer as applied when the reply is slow (#3690)
- report a timeout when the stopped command panics (#3692)
- report a worker lost before the first lease check (#3693)
- index a document again after an outline runs out of time (#3698)
- run a reconciliation that the access recheck cut off (#3700)
- report your own answer as applied when its round ends first (#3701)
- stop child processes on Windows when harnx exits (#3706)
- retry NATS and upstream at shared-mode startup (#3712)
- stop retrying a session record that can't be read (#3710)
- reconnect stdio mode after losing the upstream (#3717)
- `jira-auth-hook.py` now decodes the `go-keyring-base64:` and `go-keyring-encoded:` values that acli stores in the macOS keychain, instead of sending them to Atlassian as the API token.
- Atlas and Sisyphus now pass the pushed branch name, not its commit id, as `head` when they call `reviews_link`, so the review page can offer GitHub's pull request link. They omit `base` when the pull request targets the repository's default branch, and otherwise pass the target branch's name. Before sharing the URL, they check that `head_sha` returned by `reviews_link` matches the `head_sha` Clio reported. If they differ, they don't share the URL and stop to reconcile the branch.
- Make long plans cheaper to work with. `plans_list_notes` now returns each note's summary, capped at 200 characters, with a null `body`; only notes without a summary get a body preview. The plan, task and note getters now say how to read one section or search with `attachment_read`, and Atlas reads the whole plan once, then looks up the parts it needs.
- Add Claude Sonnet 5.6 for the Claude API and US Bedrock. Pantheon and coding agents now use Sonnet 5.6 wherever they used Sonnet 5.5, keeping the same fallback order. Sonnet 5.6 defaults to medium effort.

## 0.6.4 (2026-12-22)

### Features

- fix weekly refresh and adopt Opus 5.6 and Gemini Helium (#3599)

### Fixes

- distinguish disputed impact and missing coverage in reviews (#3597)
- count only changed files in commit comparisons (#3600)
- push back on review-driven scope and redundant tests (#3602)
- Add Claude Opus 5.6 for Claude and US Bedrock and Gemini Helium for Gemini and Vertex AI. Pantheon moves from Opus 5.5 to 5.6. Check [Anthropic’s retention requirements](https://platform.claude.com/docs/en/models/opus-5-6/migration-guide#data-retention) before upgrading. Pantheon and the coding assistant use Helium wherever they used Hydrogen. For the Gemini API, replace deprecated `gemini-4-argon` with `gemini-4-carbon` in custom configurations.
- Aristarchus surfaces concrete unresolved trade-offs from split votes as non-blocking questions and labels required test coverage separately from observed defects. Thalia exempts purely decorative behavior and accepts scoped test opt-outs in the PR description or a linked Jira or GitHub issue.
- Pantheon reviewers look for work to omit or defer, smaller fixes that address several findings, and simpler tests that catch the same regressions.

## 0.6.3 (2026-12-21)

### Fixes

- The `reviews` tool server now starts `harnx-review` with no arguments, which runs local mode on a random loopback port, instead of passing the removed `--local-mode` flag.

## 0.6.2 (2026-12-19)

### Features

- watch branches before pull requests open (#3532)
- run offline agent tests from package checkouts (#3541)
- add the Coeus product discovery agents (#3540)
- interview and review feature specs with Techne (#3551)
- let Techne hand feature specs to Daedalus (#3563)
- Pantheon agents can now read pull requests through the `github_pr` tool server instead of the `gh` CLI. Aristarchus, Atlas, Sisyphus and Pytheas get the eight read tools (pull request details, files, diffs, comments, reviews, checks and stored artifacts). Atlas also gets `comment_on_pull_request` and `update_pull_request` and answers PR feedback with them when they're registered. When it has the write tools (the local Pantheon spec grants it only the read tools) and is asked to post its review on a pull request, Aristarchus publishes it as an "Aristarchus review" artifact tied to the reviewed head commit plus a short linking comment, falling back to a bounded summary comment only when the artifact write is definitely rejected; it still stores the review-result note and replies to its caller either way. Prompts fall back to the `gh` CLI where the tools aren't registered. See docs/github-pr-tools.md.
- `github_pr_watch_pull_request` can watch a branch before its pull request exists. Pass `repo` and `branch`, plus `head_owner` for a branch in a fork and `base` to pick the branch it merges into. With no open pull request the watch reports `waiting_for_pr` and sends the session a message once one is opened, with everything already on it. The watch stops on its own when the pull request is merged or closed, or when the branch has several open pull requests, and the message says so. `github_pr_unwatch_pull_request` takes the same branch arguments and no longer needs the pull request to be open, and `github_pr_list_pull_request_watches` shows each watch's status and branch. Atlas and Sisyphus now register the watch from Clio's branch right after pushing and no longer unwatch merged or closed pull requests.
- Add Coeus and its product-discovery agents to Pantheon, including customer feedback analysis, five simulated edtech personas, and a handoff to Techne for feature design.
- Remove the bash `review_url`, `review_comments`, `review_reply` and `review_resolve` tools, the `harnx-review-client.py` machine client behind them, and `REVIEW-CLIENT.md`. Atlas and Sisyphus now collect review feedback only through the `reviews` tool server (`reviews_link`, `reviews_reply`, `reviews_resolve`), which delivers submitted reviews to the session as messages. harnx-review's machine HTTP API is unchanged.
- Remove the `wait_for_pr_stable` bash tool and its `wait-for-pr-stable.sh` script. After Clio pushes, Atlas and Sisyphus register a `github_pr` watch on the branch, give the user the delivery link (and the review link, when they made one), and end the turn instead of blocking until the pull request settles. The watch wakes them when the pull request is opened, gets comments, reviews or failed checks, stops merging cleanly, or is merged or closed. Passing checks send no message, so agents no longer report a pull request as stable.

#### New `harnx-github-pr-tools` tool server lets an agent watch a GitHub pull request with `watch_pull_request`, `unwatch_pull_request` and `list_pull_request_watches`. It polls GitHub with conditional requests and sends the watching session one message per poll with new comments, submitted reviews, failed checks, a merge conflict, or the merge or close, waking the session if it's idle. Watches are stored in a new `harnx_pr_watches` NATS KV bucket (the `pr_watches` module in `harnx-blob-store`), expire 3 days after they were last registered, and one replica polls at a time under a lease. It uses a GitHub App, `GH_TOKEN`, `GITHUB_TOKEN` or `gh auth token`, and `HARNX_GITHUB_API_URL` can point it at a caching proxy such as ghproxy. The binary ships in release archives and the Docker image. See docs/github-pr-tools.md.

Pantheon adds a `github_pr` tool server (`linger: never`), gives Sisyphus and Atlas the watch tools, and tells them to watch a pull request after opening or updating it; locally they still wait for it to stabilize first.

#### harnx-review can serve a `reviews` harnx toolset over NATS with `reviews_link`, `reviews_reply` and `reviews_resolve`. Local mode always serves it; hosted replicas opt in with `--harnx-tools` and set `--session-cluster` for routing. `reviews_link` records the calling session in the new `harnx_review_registrations` bucket, and a Submit that changes a reviewer's ready selection then prompts every linked session with the submitted feedback, the same way any harnx client sends a prompt. A link is tied to the session's creation time, so a session deleted and recreated under the same id doesn't inherit it. In hosted mode the tools act with the service's GitHub reach; see the deployment runbook for the NATS permissions they need. `NatsSession::new_with_resolved_replicas` is now public so harnx-review can do that. Pantheon adds a `reviews` tool server (`linger: never`), gives Atlas and Sisyphus the tools, and their prompts describe the `reviews_*` review workflow when the worker has those tools registered, and the bash `review_*` workflow otherwise.

Release archives for harnx-review now build in their own release job on every platform: linking the harnx runtime for these tools roughly tripled its link memory, and next to harnx-worker it would have pushed the shared job past the runners' 16 GB.

#### `harnx-review --local-mode` can now review a harnx plan.

The new `reviews_link_plan {plan_url}` tool takes a `cid:plan:<agent>/<session>/<slug>` index URL and returns `{plan_url, url, generation}`; the URL opens a page listing the plan index, tasks, notes and the `cid:media:` attachments they link. Reviewers comment on line ranges or whole items of the stored Markdown, and on whole attachments. HTML attachments preview in a sandboxed iframe without scripts and raster images show inline, both up to 8 MiB; other types show metadata only. A comment records the item revision it was made on, and the page flags it when the item has changed since. Submit prompts every session that linked the plan for the current generation, as commit reviews do. `reviews_reply` and `reviews_resolve` take either `repo_id` with `head_sha` or `plan_url`, and reject calls that name both or neither. Plan review is local mode only: hosted mode answers `reviews_link_plan` with an error and serves no plan routes. The review process needs read access to the `harnx_plans` KV bucket and the `harnx_attachments` object store, and never creates them. Review documents now store `repository` as optional and comment anchors can carry a `plan` anchor, so an older `harnx-review` binary can't read plan review records written by this one; local mode runs one process per worker, so this only matters when binaries of different versions share a NATS account.

Pantheon gives Daedalus `reviews_link_plan`, `reviews_reply` and `reviews_resolve`. When `reviews_link_plan` is available, its prompt tells it to offer the review URL after storing a plan, then update the plan and reply to and resolve each submitted comment with `plan_url`. The shared review feedback prompt for Atlas and Sisyphus notes that reply and resolve accept `plan_url`.

### Fixes

- wrap and copy transcript code blocks (#3513)
- withhold stalled comment cursor; name redirects (#3521)
- reuse committed prompts during attach recovery (#3520)
- ground Coeus and Daedalus plans in interviews (#3546)
- start Coeus interviews with problem discovery (#3549)
- Have Coeus start its interview by clarifying the problem or opportunity, who it affects, and what better would look like. Coeus uses the resulting evidence to recommend whether the proposal is worth pursuing.
- Let Coeus read complete submitted plan feedback with reviews_feedback, including revision-pinned pages, before revising a brief or replying. Keep browser review links for users rather than agent feedback retrieval.
- Read complete submitted plan and diff feedback through shared, revision-pinned pagination on native reviews_feedback and HTTP routes. Oversized submissions provide exact retrieval arguments instead of agent browser fallbacks; draft feedback stays private and stale continuations fail explicitly.
- Techne now focuses feature specs on requirements and observable behavior. You can hand the spec to Daedalus for a separate implementation plan or to Sisyphus for direct implementation.
- Have Techne ground feature specs in the user's interview answers and invite browser or chat review before implementation handoff. Save the Techne spec separately from its source discovery brief and incorporate feedback into the saved acceptance criteria and designs.
- Add a per-server `linger` setting to worker-managed tool servers. In a `tool_servers/*.yaml` file, `linger: <seconds>` overrides the worker-wide 60-second idle window for that server, and `linger: never` prevents idle shutdown until the worker shuts down. A crashed `never` server stays down until the worker restarts. Leaving `linger` unset keeps today's behavior. Edits to `linger` take effect after a worker restart. A server whose first start was abandoned, for example by a timed-out tool reservation, is now started by the next request instead of staying unavailable.

#### `harnx-review` no longer holds a request open while it clones a repository or fetches a missing commit. The clone or fetch runs as a background job; the request waits up to 3 seconds and, if the job hasn't finished, answers HTTP 503 `{"error":"preparing","message":"cloning repository; retry shortly","retry_after_seconds":2}` with `Retry-After: 2`. Retrying succeeds once the job lands, and closing the page or dropping the request doesn't cancel it. Branch freshness refreshes no longer delay a response: it serves the tip already cached while the refresh runs. `reviews_link` starts the clone in the background so the page usually finds it under way. Each process runs at most 4 clone/fetch jobs at a time. A clone that fails for a repository reason, such as exceeding the size limit, is recorded under `.failures/` in the cache root, and every process sharing the root returns that error for 3 minutes without retrying the clone. Job failures are logged to stderr.

The pantheon machine review client's `url` operation retries `preparing` for up to 240 seconds, honouring `retry_after_seconds`, and then returns `{"error":"review_preparing",...,"retry_after_seconds":n}`. `comments`, `reply` and `resolve` don't retry and return the same `review_preparing` result.

#### Have Coeus and Daedalus ask follow-up questions when an answer could change the recommendation or plan. Carry agreed scope and rationale into saved briefs and plans, and use fresh-reader review to catch consequential assumptions before handoff.

Offer a browser review of the saved brief or plan when the local review server is available, and use submitted comments to continue the interview.

## 0.6.1 (2026-12-15)

### Features

- keep new sessions' logs in shared cohort streams (#3441)
- extend self-compaction to Pytheas and Atlas (#3487)
- Stop a turn that keeps compacting without new input. A new `max_compactions_without_input` setting (global, per agent front matter, or `HARNX_MAX_COMPACTIONS_WITHOUT_INPUT`) ends the turn with the new termination kind `compaction_limit` after that many compactions since the last user prompt or steering message; one-shot runs exit with code 2, and sending another message to the session resumes it from the saved summary. Compaction summaries now also include a progress check that says whether the agent is progressing, stalled or looping. The shipped Pantheon agents, `coder` and the example agent set the limit (10 for `iris`, `hephaestus`, `sisyphus`, `atlas` and `coder`, 5 for the rest).
- Add a scoped HTTP review client and tools for URLs, submitted comments, replies and completion. The PR waiter can poll submitted feedback on an exact pushed SHA before a PR exists, with explicit channel failures and bounded executable waits for cloud bash.

#### Pytheas and Atlas now get context-size notes at 180,000 tokens and can compact their own context with `harnx_agent_session_compact`, as Iris and Hephaestus do. Pytheas's automatic threshold stays at 800,000 tokens. Atlas's rises from 200,000 to 300,000 so that it has room to reach a task boundary after the first note.

Iris's automatic compaction threshold drops from 600,000 to 300,000 tokens. Iris often kept working past the first note, so its requests grew larger than before self-compaction was added.

### Fixes

- update assistant-ui (#3438)
- update dependency @assistant-ui/react-markdown to v0.14.27 (#3442)
- bind actor requests to the authorized session incarnation (#3450)
- update rust crate nkeys to 0.6.0 (#3473)
- recover an invocation's reservation after a failed own-stream lookup (#3463)
- track repeated history reads in ResultRepeatGuard (#3478)
- align loop-guard replay with live withheld markers (#3484)
- Raise the shipped `max_compactions_without_input` limits so they only stop turns that have clearly gone wrong. The old values (10 and 5) were close to what healthy turns reach: productive implementer turns in saved sessions hit 5–6 compactions without new input, and orchestrators run for many hours without any. Looping sessions reached 22–28. The limits are now 50 for `atlas`, `sisyphus` and `daedalus`, 30 for `iris`, `hephaestus`, `plato` and `coder`, and 20 for every other agent.
- Document standalone `harnx-review` deployment, two-replica NATS and prefix-preserving private mTLS ingress setup, credential and source-mode boundaries, packaging, agent client workflow, and isolated local startup verification.
- Keep review and GitHub credentials out of generic Bash subprocesses; authenticate review templates with tool-scoped environment inheritance in both sandbox modes and keep environment values out of sandbox launcher arguments.

## 0.6.0 (2026-12-12)

### Breaking Changes

- exported trace span names change from `llm_request`,
`tool_call`, and `agent_turn` to `chat {model}`, `execute_tool {tool}`,
and `invoke_agent {agent}` (or bare operation names when empty).
- exported trace span names change from `llm_request`,
`tool_call`, and `agent_turn` to `chat {model}`, `execute_tool {tool}`,
and `invoke_agent {agent}` (or bare operation names when empty).
- exported trace span names change from `llm_request`,
`tool_call`, and `agent_turn` to `chat {model}`, `execute_tool {tool}`,
and `invoke_agent {agent}` (or bare operation names when empty).

### Features

- align GenAI span names and add opt-in content export (#3235)
- read and write cohort session logs, creation off (#3266)
- save Aristarchus review records with script tools (#3290)
- move direct session-stream users onto the log layer (#3291)
- delete a cohort session's log in the deletion cascade (#3300)
- retain oversized tool results under opt-in output policies (#3338)
- search earlier results and index compaction sources (#3335)
- sweep cohort streams in the session GC (#3343)
- report cohort streams in session stats and harden the … (#3365)
- preview UI mockups and flow diagrams from Daedalus plans (#3397)
- harmonize plans read limits and explicit overflow errors (#3404)
- Daedalus links HTML mockups and flow diagrams in plans and chat. UI mockups use the project's design system when available. HTML attachment links open in the default system viewer from the TUI and in a new browser tab from the Web UI. Clio includes the linked HTML files when publishing a plan snapshot to GitHub.
- Add an attribution footer to GitHub comments that agents post through dedicated tools. Middleware `tool_input()` now includes the current `model` (as `client:model`). The example `github-token.yaml` gains a `github-mcp-attribution` middleware for the GitHub MCP comment and review tools. Pantheon adds `bash_gh_issue_comment`, `bash_gh_pr_comment` and `bash_gh_pr_reply`, grants them to Atlas and tells it to use them instead of `gh`. Pantheon and Coding declare the `github-attribution` middleware, and their prompts no longer forbid footers that tools add. Raw `gh` and `curl` posts get no footer.
- Aristarchus publishes findings and its verdict in bounded plan notes. Read review-result from any worker and follow its continuation links.

#### Agents can now compact their own context at a point they choose, using a soft threshold and their own resumption notes.

A new per-agent setting, `compact_notice_tokens`, makes harnx add a `[Runtime note]` each time the request context crosses a new multiple of it (180K, 360K, 540K for `180000`). The note reports the context size, the thresholds, the share taken by tool results and the three largest results, and suggests compacting at the next natural boundary. Unset or `0` turns the notes off, and the setting is independent of `compress_threshold`. It exists only in agent config and front matter.

The new built-in tool `harnx_agent_session_compact`, enabled through `use_tools`, compacts the session with the agent's own notes. In `notes` mode no compaction-agent request is made and the notes stand in for the summary. In `summarize` mode the compaction agent summarizes the earlier history and the notes follow it verbatim. The tool rejects calls that wouldn't help: context well under the threshold, little to reclaim, empty or over-long notes, or other tool calls in the same round. It needs `harnx_agent_session_history_read` enabled. Threshold compaction is unchanged and remains the backstop.

Pantheon adds a shared self-compaction section on when to compact and how to write notes, used by Iris and Hephaestus. Both now set `compact_notice_tokens: 180000`, raise `compress_threshold` from 200000 to 600000, and list `harnx_agent_session_compact`. The raised hard threshold means longer sessions on these two agents send more context per request. The package now requires harnx 0.37.0: older harnx ignores the new key when it loads the agents, and `harnx validate` reports `unknown-key` for `compact_notice_tokens` and `unknown-tool` for `harnx_agent_session_compact`.

#### Read complete review and publication records, not discovery previews.

Plan-note review readers request explicit sufficient plans budgets with `on_overflow: error` on every page, check document identity and body, and distinguish missing required notes from read failures. Follow complete continuation chains before synthesis or publication; unresolved read failures remain gaps in partial results, never evidence for a complete verdict. Publication uses full getters rather than first-line task/note list previews. Structured script reads consume `structuredContent` without duplicate text.

Ship Pantheon and the native plans server together with harnx 0.37.0+, the first Rust release containing these flags. Pantheon's minimum matches that pending minor release. Explicit application budgets do not bypass native broker/journal limits or the independent final model-output cap; MCP preview replacement and beyond-transport document paging remain outside this guarantee. The upstream plan-note workflow replaces the removed review-save helpers; no file-backed review store or validation helper is restored.

### Fixes

- restore the Bash prompt budget and stabilize flaky tests (#3258)
- update rust crate jsonschema to 0.64.0 (#3248)
- fix test races and Python host-call timeout status (#3283)
- flush worker shutdown NAKs and fix fault-injection test races (#3292)
- reject findings notes older than the review snapshot (#3293)
- update rust crate process-wrap to v11 (#2993)
- update the AG-UI adapter to 0.1.13
- update rust crate tree-sitter to 0.27.0 (#3123)
- update rust crate metrics-exporter-prometheus to 0.19.0 (#3254)
- update rust crate bashkit to v0.23.0 (#3069)
- update dependency @radix-ui/react-dropdown-menu to v2.2.2 (#3315)
- update rust crate fancy-regex to 0.21.0 (#3325)
- update dependency @radix-ui/react-dropdown-menu to v2.2.3 (#3354)
- flag avoidable scope in pull request reviews (#3372)
- keep observer-backed writes in the session their cut pinned (#3369)
- update dependency @radix-ui/react-dropdown-menu to v2.2.4 (#3376)
- update rust crate jsonschema to 0.65.0 (#3383)
- harden session logs before cohort creation is turned on (#3387)
- retry the record read before creating a session's stream (#3388)
- regenerate session titles on events instead of a timer (#3395)
- preserve review scope and paged gaps on resume (#3400)
- keep pre-submit checks with Atlas and Sisyphus (#3407)
- Aristarchus flags avoidable scope and requests changes when it prevents reliable review. Findings identify a safe cut and explain what it makes easier to verify.
- Atlas and Sisyphus keep responsibility for pre-submit checks. Clio reuses passing results for equivalent delivery rebases when allowed and returns to the caller if fresh checks are needed.
- The Pantheon compaction prompts ask the summarizer for a "Sources worth reloading" section: at most 15 one-line entries, each with what the source is, what it established and its `call_id`, copied exactly from the transcript's `<tool_result call_id="…">` attribute or from the earlier summary's section. Entries carry forward across compactions, merged and pruned to the cap. The section says how to reread a source, how to continue a scan that stopped (`status: "scanning"`, or a text reply saying the scan stopped), and how to target a listed entry with `index_min` when a `call_id` repeats. The researcher prompt words it for research sources (URLs, documentation versions, what each answered) and keeps two fetches of one URL apart, each with its own `call_id`, when they returned different content.
- Use short group IDs for review notes and tasks. On resume, recheck materially changed scope and retain unaffected assessments. Readers can retrieve all coverage gaps through the result’s separate gap pages.

## 0.5.2 (2026-12-02)

### Features

- render shared server instructions once per request (#3110)
- add Tree-sitter outlines and targeted source reads (#3115)
- bash tool takes env for passing text into a script (#3125)
- stop re-fetching large results after every compaction (#3138)
- support JSON and YAML structural reads (#3142)
- make the implementers a model ladder (#3139)
- support outlines and selected source reads (#3152)
- validate review inputs and structured findings (#3169)
- offer bounded outlines for oversized tool output (#3175)
- script tools can declare their result fields (#3181)
- account for every model request in trace spans (#3145)
- add bounded outlines and selected source reads (#3186)
- bound review groups and resolve scoped guidance (#3185)
- honour first-line shebangs in script-mode bash tool (#3203)
- Prepare bounded Aristarchus review groups with scoped instruction provenance and focused advisory checklists, retain oversized files as deferred coverage, and preserve change-wide contract reviews.
- Track Aristarchus review inputs and file/domain coverage in JSON, validate finding excerpts against changed source, and report incomplete reviews without approving them.

#### Pantheon's general implementers are now a ladder of model strength and cost: Hermes, Arachne, Hephaestus and Plato.

Breaking: the `athena` and `hestia` agents are removed. Patches, sessions and `use_tools` entries that name them (`athena_session_*`, `hestia_session_*`) stop resolving; use `arachne` or `hephaestus` instead.

- `arachne` is new: it takes well-specified work that follows existing patterns, including test fixes and dependency updates, on Sonnet 5.5 first.
- `hephaestus` is the default implementer and now starts on Opus 5.5, then Sol 6.2 at high effort. Its prompt gains the role guidance the other implementers have: find the cause before fixing, finish a refactor at every call site, and say when the task as described would give a worse result.
- `hermes` takes over mechanical chores and Hestia's optional direct MiniMax fallback. Its Bedrock fallback is now Luna instead of MiniMax M2.5, which stops at 8K output tokens.
- Atlas and Sisyphus choose between the four by difficulty and send anything unclear to `hephaestus`.
- Seven agents no longer start on GLM 5.3: Metis, Urania and Nemesis start on Opus 5.5, Opis on Sol 6.2, and Mnemosyne and Tyche on Gemini 4 Hydrogen. Rhadamanthus stays on GLM 5.3 so the three Judges use three model families.
- Erato and Iris fall back to Kimi K3 on Bedrock, because GLM 5.3 can't read images.
- The compactors try Bedrock Luna before Gemini 3.5 Flash-Lite and Haiku 5.5.
- Apollo no longer lists `plans_list_tasks`, which no other implementer had.

### Fixes

- make reusable Responses instructions cache eligible (#3105)
- don't read stdin when the prompt is given as arguments (#3134)
- use provider counts for context budgets (#3141)
- keep plan and file mutation results compact (#3156)
- make review fixtures portable on Windows (#3182)
- keep what tool results said so agents stop re-reading (#3189)
- queue a session's fenced appends instead of racing them (#3214)
- Compaction summaries keep more of what tool results said, so agents have less reason to read the same files again after each compaction. The summarizer now sees the text each tool result gave the model (up to 32,000 characters per result; the oldest results are still dropped when the summarizer's own window is full) instead of the one-line summary written for the person watching, and the compaction prompts ask it to keep what those results showed. History reads no longer get "unchanged result" pointers, which nested. Agents can set a default `compress_threshold` in their front matter; a session override still wins, and the threshold stays capped at 90% of the model's input limit. Pantheon's research agents (Pytheas, Librarian, Zosimus, Oracle) and its 12 review Muses default to 800,000 tokens, and the other agents to 200,000.
- Tighten Pantheon agent prompts: shared guidance no longer repeats what tool descriptions already say, duplicated and general-knowledge instructions are gone, and each agent's prompt is substantially shorter.

#### `bash_exec` and `bash_spawn` take `env` as a list of `{name, value}` entries.

This lets OpenAI strict mode send both tools strict. A variable named twice is rejected as a recoverable error, like an invalid name, and only `{name, value}` objects count as entries. The older `{name: value}` map and `null` are still accepted. The shipped proxy-auth middleware and the example credential middleware accept either form and forward the list form; the credential middleware rejects malformed or repeated entries before the provider's values replace them.

Custom middleware that edits `env` on `bash_exec` or `bash_spawn` now receives the list form from model calls and must stop treating it as a map. `docs/middleware/configuration.md` (section "Bash env is a name/value list") shows how to handle both forms.

In bash scripts, a tool parameter that is a list of `{name, value}` strings is now a repeated `--flag NAME=value` option, split at the first `=`: `bash_exec --env FOO=bar` or `fetch_fetch_markdown --headers Accept=text/html --headers X-Token=abc`. A value without `=` or an empty name is a usage error (exit 2) that doesn't quote the argument. `help <tool>` shows `[--env <name=value>]...`, and `--json` and Python `tools.NAME(...)` still take the list of objects.

#### Navigate Markdown, Rust, TypeScript/TSX and Python with fs_read outlines and targeted section/symbol reads.

Outlines expose bounded hierarchies, signatures, source ranges and snapshot-bound identifiers. Selection includes Markdown subtrees and code documentation/attributes, reports ambiguous or stale references, and supports byte continuation. Grammars ship in the binary and indexes cache working-tree content. Agent discovery guidance uses structural navigation selectively while preserving mandatory instruction loading.

#### Render shared tool-server instructions once per model request and reduce repeated subagent tool documentation.

Native tool servers can register a Jinja instruction template, rendered when their tools are selected directly or through Bash code mode. Subagent session tools share one delegation guide across all targets while retaining full CLI/MCP help, parameter contracts and target deadline guidance. Bash code mode uses the same mechanism for its language guide, and compaction estimates account for the compact definitions plus shared instructions.

## 0.5.1 (2026-11-29)

### Features

- support mTLS for schema fetching (#3090)
- support stable OpenAPI 3.1 and 3.2 specifications (#3091)

### Fixes

- update rust crate a2a_lf to v0.4.3 (#3079)
- update rust crate a2a_pb to v0.4.0 (#3083)
- update rust crate a2a_server_lf to v0.6.0 (#3086)

## 0.5.0 (2026-11-29)

### Breaking Changes

- Python in scripts calls tools as tools.NAME(...) (#2966)

### Features

- help lists the fields of a tool's JSON result (#2914)
- report a change at a chosen level, a one-line summary in… (#2930)
- assess simplicity and test value in reviews (#2975)
- add harnx validate to check config before deploying (#2961)
- add previews and pending file controls (#2989)
- report script usage with harnx info script-usage (#3029)
- Clio now publishes a clean rendering of a stored plan to `refs/plans/<branch>` via the `bash_publish_plan` tool during a PR delivery, adding `Plan: <blob URL>` to the delivery commit next to `Plan-Id:`. The publisher (`scripts/publish_plan.py`) takes the rendered Markdown as a call parameter, scans it for secrets and email addresses, checks the GitHub destination and repository visibility, commits on top of the remote plan ref (reusing the commit when the content is unchanged), and pushes without force.

### Fixes

- update rust crate determinator to 0.13.0 (#2891)
- update dependency @assistant-ui/react-ag-ui to v0.1.11 (#2836)
- connect without waiting before the first attempt (#2918)
- update assistant-ui (#2937)
- resolve snapshot ids without refs, and teach an undo that applies (#2946)
- Improve plan and code reviews to compare simpler approaches, challenge costly requirement assumptions explicitly, detect vacuous and unnecessarily slow tests, and identify safe removal of obsolete code, tests, and documentation. Keep optional improvements non-blocking and scope Argus verification to repository policy.

#### Python in scripts now calls tools as `tools.NAME(...)`, in the `bash` tool, in a script tool's `python:` body, and in middleware and hook scripts.

`call_tool(name, args)` is removed from every Python context, and a script that still uses it fails with `NameError`. Convert a call by passing the tool's schema properties as keywords: `call_tool("x", {"a": 1})` becomes `tools.x(a=1)`. Required properties may also be positional, a property name Python cannot spell is passed as `**{"from": 1}`, and a tool whose name is not an identifier or is chosen at run time is `getattr(tools, name)(**args)`. A script that can call tools cannot start with a `from __future__` import.

Upgrade the `coding` and `pantheon` packages together with harnx (`harnx-pkg update`). An installed older package on a newer harnx fails its `proxy-auth` middleware with `NameError: name 'call_tool' is not defined`, and because that middleware denies on error, every `bash_exec` and `bash_spawn` is refused until the packages are updated. A newer package on an older harnx fails the same way on `tools`.

A wrong tool name raises `AttributeError` and a wrong argument raises `TypeError`, before the tool is called. A keyword the tool's schema does not list is now a `TypeError`, unless the schema allows additional properties or lists no properties at all; `call_tool` passed any object through. In the `bash` tool a call returns what the tool's command prints with `-o json` as a dict, or its text as a string, and a tool failure raises `RuntimeError`. In script tool bodies, middleware and hooks a call returns what `call_tool` returned there. In middleware a tool's own error comes back as a result marked `is_error` (or `isError`) that the script must check, and only a call that cannot complete ends the run. `help <tool>` shows the call on a `PYTHON` line. The shipped `coding` and `pantheon` middleware are converted. The old limit of about 95 Python invocations per script no longer applies.

## 0.4.23 (2026-11-24)

### Features

- file tools behave like shell commands in bash scripts (#2847)
- script tools' Bash bodies get the tools' shell forms (#2853)
- commands and fetches behave like shell commands in bash… (#2856)

### Fixes

- update dependency @radix-ui/react-dropdown-menu to v2.2.1 (#2884)
- update rust crate lru to 0.19 (#2892)
- give the claim continuation's run request its snapshot features (#2905)

## 0.4.22 (2026-11-23)

### Features

- stream live progress from JSONL tool templates (#2714)
- make script-mode tool commands pipeable (#2838)
- move shipped agents to GPT-6.2, Fable 5.2 and Gemini 4 (#2839)
- return image blocks and offload large tool images (#2844)
- Bash tool templates can declare `protocol: jsonl` to stream live progress to the TUI and Web UI, and `wait_for_pr_stable` uses it to keep the link to open or view the pull request on screen while it waits.
- Migrate pantheon bash tool execution from legacy hooks to in-process proxy-auth middleware, backed by the dedicated `proxy_auth` tool server.

#### Return MCP image blocks from `harnx-fetch-tools` (`fetch_html`, `fetch_markdown`, `fetch_txt`, `fetch_json`, `fetch_readable`) for PNG, JPEG, GIF, and WebP responses up to 5 MiB. Unsupported image formats (such as SVG and AVIF) and images over 5 MiB return clear errors, while existing SSRF protections and `fetch_youtube_transcript` behavior remain unchanged.

When a successful native NATS tool reply exceeds the completion budget because of inline images, the toolset server now stores those images as session-owned `cid:media:` attachments and replaces them with `resource_link` blocks so the model still receives them. This covers `fs_read`, `fetch_*`, `attachment_read`, and the Kubernetes sandbox gateway.

Also allow `erato` in `pantheon` to call `fetch_fetch_markdown` for public image URLs without a sandbox, and update the `pantheon` and `coding` fetch tool configs and READMEs for image support.

#### Move the shipped agents to GPT-6.2 Astra and Sol, Claude Fable 5.2 and the Gemini 4 Carbon, Neon and Hydrogen models.

Oracle and Plato use GPT-6.2 Astra at maximum effort, then Fable 5.2 and Gemini 4 Carbon. Every Sol 6.1 slot becomes Sol 6.2 at the same price. Gemini 3.8 Flash slots become Gemini 4 Hydrogen, which costs twice 3.8 Flash's introductory price until December 31, 2026 and the same afterwards. The other Gemini 4 Argon slots, including Minos, become Gemini 4 Neon.

The model catalog adds `:high` and `:max` aliases for `gpt-6.2-astra` and `gpt-6.2-sol` and drops their sampling parameters. Gemini 4 Carbon, Neon and Hydrogen now reserve one request's 65,536 output tokens inside their shared 1,048,576-token window instead of listing the whole window as the output limit.

### Fixes

- update rust crate a2a_server_lf to v0.5.3 (#2579)
- have Clio rebase before it squashes (#2731)
- update assistant-ui (#2745)
- update dependency @assistant-ui/react-markdown to v0.14.26 (#2749)
- update dependency @ag-ui/client to v1.0.4 (#2748)
- return the final reply from sub-agent waits, not a transcript page (#2806)
- update assistant-ui (#2822)
- update dependency @ag-ui/client to v1.0.5 (#2824)
- Clio now rebases a branch onto its base before squashing it, so a base that moved on since the branch was cut no longer has its new changes undone inside the squashed commit.
- Update package README tool servers table to document in-process proxy-auth middleware, the bundled `proxy_auth` tool server, and attachment tools.
- Claude Fable 5.2 answers HTTP 400 to a request that identifies itself as a Claude Code release older than 2.1.290. If your own `claude` client config sends Claude Code's `user-agent` and `x-anthropic-billing-header`, raise the version in both before selecting `claude-fable-5-2`; clients that use `CLAUDE_API_KEY`, including the ones the packages ship, are unaffected.
- Sisyphus and Atlas no longer run Argus on the final task before review, on fixes for review findings, or alongside Aristarchus. Argus stays the quick check between tasks, and the pre-submit checks and Aristarchus review cover the rest. Changes that skip the review still get an Argus pass on the final task.
- Move Daedalus's Atlas handoff and the tool-confirmation demo from legacy hook approvals to durable in-process middleware confirmations. Document frontend answers, save/restore, crash recovery and safe cluster rollout.
- Advertise direct child approval and middleware confirmation requests in sub-agent tool results and live progress, with exact request identities. Synchronous `session_prompt` now returns a non-error blocked handle so callers can continue with `session_wait` after the user answers.
- Compaction summaries no longer report an agent's instructions to its delegates as the user's own requests. The summarizer now receives the transcript as speaker-tagged elements (`<user>`, `<assistant>`, `<tool_call>`, `<tool_result>`, `<runtime_note>`) instead of headings, our own tag names inside message text are escaped, and a `<kept_after_summary>` block shows which messages, including the user's latest prompt, are replayed verbatim after the summary. The packaged compaction prompts and the built-in summarizer prompt explain the tags.

#### `session_wait` and `session_send` with `wait` now return the child's final reply instead of a page of its transcript.

A settled prompt's result carries the child's last reply as `response`, thinking stripped, the same text `session_prompt` returns, and a failed turn's error as `failure`. A reply too long for the 128 KiB result is cut short and marked `response_truncated: true`. Before, both tools returned up to 128 KiB of the turn read forward from the prompt, so a long child's reply was cut off and every repeated wait on a running child returned the same oldest events.

A wait that ends while the child is still running returns `activity` instead: the child's tool call count, token usage and title, and its latest tool step (the start of its narration and up to four calls with trimmed arguments). `include_partial: false` leaves it out.

The `read` option is removed from both wait tools; use `session_load` with `prompt_id` to read a prompt's transcript. Pantheon's delegation guidance describes the new result fields.

## 0.4.21 (2026-11-16)

### Fixes

- prefer bounded waits to preserve prompt caches (#2710)
- derive Claude thinking aliases and models from LiteLLM (#2709)
- drop models when all of a provider's entries are dead (#2711)
- Prefer repeated four-minute waits for work expected to finish within roughly two hours to help keep the model's prompt cache warm, even when there is no other work to do. Reserve indefinite waits for longer idle periods.

## 0.4.20 (2026-11-15)

### Features

- have Pantheon reviewers read before executing (#2656)
- route reviews by file kind and audit dependencies (#2660)
- compress the tool invocation journal bucket with S2 (#2666)
- expire deleted-session tombstones and standalone rows (#2668)
- collect read-only sessions and orphan streams that hold messages (#2671)
- cap agent waits at 240 seconds and end them early on new messages (#2677)
- let agent callers join a busy child session's active turn (#2694)
- Add asynchronous sub-agent delegation guidance to Pantheon agents, including prompt templates and tool selections for `session_send`, `session_wait`, and bounded `session_load`.
- Select Pantheon reviewers by file kind and add Laocoön to audit upstream dependency changes without executing package code, with focused docs, mechanical-change and test reviews.
- Let parents send messages to running children with `session_send` or `session_prompt`. The message joins the child's current turn and wakes waits that stop on new messages. Joined messages keep the turn's existing deadline; `timeout_secs` doesn't extend it. Parents can use the returned `session_send` handle to wait for the response to their message. Waiting is namespace-wide: `session_wait` and prompt-scoped `session_load` accept any caller in the agent namespace, not only the parent that dispatched the prompt.

#### Waits on sub-agents and background commands now default to and cap at 240 seconds, accept `forever: true`, and return early when a new message arrives.

Breaking argument changes:

- Every wait takes `seconds` (1 to 240, default 240) or `forever: true`, not both. `0` and values above 240 are rejected.
- `bash_spawn`'s nested `wait.timeout_secs` is now `wait.seconds`, and `bash_wait`'s `timeout_secs` is now `seconds`. The old names are rejected.
- `session_wait` takes `seconds`, `forever`, `include_partial` and `read` at the top level; the nested `wait` object is removed.
- `bash_spawn`, `bash_exec` and command templates take `timeout_secs` from 1 to 86400, and 86400 (24 hours) is the default for all three. `0` no longer means no deadline. A spawn killed at its deadline reports `status: timed_out`.
- `bash_spawn`, `bash_wait` and `bash_status` now reject any argument they do not declare instead of ignoring it, which matters for third-party MCP clients of `harnx-bash-tools`.
- `status` is now a built-in bash tool, so a command template cannot use that name or any other built-in name. A template passed with `--tool` or `--tools-dir` fails startup, and an auto-discovered one is skipped with a warning. The `--enable-tool` example in `docs/bash-mcp-server.md` now names a template `service_status`; a config that used `--enable-tool status` for its own template must rename it.

New tools and results:

- `bash_status` reports a spawned command's state without waiting. For a sub-agent, call `session_load` with `prompt_id`.
- A wait can end early with `stopped_by: "new_message"` (a new message arrived for the waiting agent) or `stopped_by: "caller_deadline"` (60 seconds before the agent's own run deadline). Neither is an error. Waits over the k8s-sandbox proxy and MCP stdio routes run to their limit.
- `session_wait` no longer reports `unknown` after a child compacts mid-turn.

### Fixes

- ground interviews in research and clarify plan handoffs (#2659)
- delete a session's rows without leaving purge markers (#2663)
- keep leases expiring, and leave expiring markers on release (#2675)
- compact sub-agent session wait transcripts (#2684)
- stop deletions leaving permanent markers in sessions, plans and attachments (#2686)
- anchor sub-agent status rows to tool calls (#2699)
- include tool discoveries in session title context (#2696)
- Bound note bodies returned by `list_notes` to concise previews. Use `get_note` to read full note contents.
- Ground Daedalus interviews in repository research, remove question and round quotas, and preserve consequential decisions in implementation plans. Metis proposes only unresolved decisions after reconnaissance, and Momus checks requirement coverage, cross-task contracts, and verification from the written plan before Atlas handoff.
- Make Pantheon's code review cheaper and faster. Muses and Judges now review by reading the code and quoting CI results, and report a missing test or a manual check rather than running tests, linters or builds themselves, unless reading can't settle a finding. Aristarchus keeps the previous verdict when a rebase leaves a PR's own diff unchanged, and reviews only the files that changed since the last round. Before review, Sisyphus and Atlas run the repository's pre-submit checks rather than the whole suite. They skip the review for rebases that leave the PR's commits unchanged, docs-only edits and comment replies. Minos now runs on Gemini 4 Argon. The shared shell guidance in both packages now asks for a `bash_exec` timeout well past a command's usual run time, and for terminating a spawned command that runs well past its usual time without new output.
- Allow bash command templates to opt in to new-message interruption with `on_user_message: terminate`. Interrupted templates terminate their process group and return partial output with `stopped_by: new_message`. Enable this for Pantheon's PR stability waiter so agents can read new messages before restarting the wait.

#### Add optional nested `wait` configuration to `bash_spawn` with duration and output-filtering controls, preserving process lifecycle on wait expiry and updating eligible agent guidance.

- `bash_spawn` accepts an optional nested `wait` object with `head_lines`, `tail_lines`, `max_output_bytes`, and `grep`.
- Omitting `wait` preserves immediate spawn behavior. Wait expiry returns partial output without terminating the running process. The wait's duration fields are described in the bounded soft waits release note.
- Shipped `coding` and `pantheon` agents with the full shell execution trio (`bash_spawn`, `bash_wait`, `bash_terminate`) now prefer `bash_spawn` with nested `wait` for tests, linters, and builds, with `bash_wait` or `bash_terminate` for post-expiry management. `bash_exec` remains available for quick synchronous commands.
- MCP tool listings now carry each tool's request-timeout policy in `_meta` (`timeout_secs`): `harnx-mcp-bridge` copies it into `ToolSpec.timeout_secs` for its NATS registration, and `harnx_toolset_server`'s MCP adapter writes it from native specs. Bash `spawn`/`wait`/`exec` advertise `0` (no elapsed deadline) on this route, matching the native NATS toolset, so a bridged nested spawn wait returns its first execution_id-bearing response instead of expiring at the caller's 60-second request backstop. Third-party MCP servers that advertise nothing keep the caller's default backstop; malformed values are ignored rather than disabling a deadline. Direct stdio clients are unaffected.

#### Add reserved output-control parameters (`head_lines`, `tail_lines`, `max_output_bytes`) to command templates and disable per-line clipping when `max_output_bytes` is explicit on bash paths.

- Command templates automatically expose `head_lines`, `tail_lines`, and `max_output_bytes` alongside `timeout_secs`. Declaring any of these names in a template's `parameters` map fails at load time.
- Passing `max_output_bytes` explicitly disables per-line middle clipping across `bash_exec`, `bash_spawn` wait and status outputs, `read_exec_log`, command templates, and the in-process `bash` script tool.
- Command-template truncation hints omit `read_exec_log` and reference only `max_output_bytes`, `head_lines`, and `tail_lines`.
- Templates can declare optional `output:` defaults for `head_lines`, `tail_lines`, and `max_output_bytes`. Non-negative integers only; unknown keys and invalid defaults fail loading. Caller arguments override each field independently. A template-set byte limit also disables per-line clipping.
- Ship `gh_issue_view` and `jira_view` with a default byte limit of 65536.

Before upgrading, rename or remove template parameters named `head_lines`, `tail_lines`, or `max_output_bytes`. Templates supplied through explicit `--tool`/`--tools-dir` configs fail at startup if they declare these names; auto-discovered package templates with colliding parameters are skipped with a warning.

## 0.4.19 (2026-11-04)

### Features

- add write_attachment tool to fs and sandbox toolsets (#2566)

### Fixes

#### Add fs_write_attachment to copy session attachments into files, including in sandboxes.

Sandbox operators must update the sandbox pod image or manifest to run `harnx-fs-tools` with `--sandbox-transport` (or `HARNX_FS_SANDBOX_TRANSPORT=1`) and replace existing pods so the gateway can deliver attachment bytes via `write_bytes`.

`--sandbox-transport` and `HARNX_FS_SANDBOX_TRANSPORT=1` work only with `--mcp-http`; other modes exit at startup, so don't set the environment variable on shared manifests used by non-HTTP fs servers.

## 0.4.18 (2026-11-03)

### Fixes

- update assistant-ui (#2560)
- update dependency @ag-ui/client to v1.0.3 (#2563)
- update dependency @assistant-ui/react-markdown to v0.14.24 (#2564)
- update dependency @assistant-ui/react-syntax-highlighter to v0.14.7 (#2567)
- update rust crate a2a_lf to v0.4.2 (#2568)
- update rust crate a2a_pb to v0.3.2 (#2578)
- Encourage structural code edits with ast-grep, with examples for API migrations and changes scoped to a named function, plus guidance to apply and inspect narrow edits in one tool call, preview broad or uncertain rewrites, and validate the results.
- Bound plan, task, and note listings to 20 items by default (maximum 100), return `{items, next_cursor}` for key-based pagination, and fetch only page document bodies. Plan listings default to the caller's session; use `all_sessions: true` to list every session. Count tasks and notes from live keys and renew activity only for returned plans. Document cursor handling and filtered task pages in agent instructions.

## 0.4.17 (2026-10-31)

### Features

- refresh models and harden provider fallback (#2496)

#### Refresh agent fallbacks with GPT-6.1 Sol for coding and judgment, GPT-6.1 Terra for writing, visual work and research, and Claude Haiku 5.5 for small tasks and compaction. Preserve compatible Terra request settings and Haiku adaptive thinking through catalog refreshes.

Upgrade GLM 5 slots to Bedrock GLM 5.3 with explicit high reasoning effort, and reasoning-heavy Gemini fallbacks to Gemini 4 Argon. Atlas tries Argon after both Sol routes. Route native Gemini streaming requests correctly and keep Argon within the supported per-request output and unified context limits.

Prefer Luna for all compactors and Hestia, replace the compactors' 4K-output Bedrock GLM fallback with Luna, and add MiniMax M3.1 Flash as Hestia's direct fallback at low effort. Offer optional direct Z.AI routing while retaining Bedrock. Preserve MiniMax and GLM reasoning during tool continuation. Try another model on specific model availability errors or incompatible image/context input, without cooling down models solely for request incompatibility; malformed requests still stop the chain.

Collect the Codex backend's required event stream for non-streaming callers so subscription-based compaction also works when streaming is disabled.

Reject filtered Codex partial responses, retain custom Argon request patches during regeneration, and apply thinking binding controls on Vertex so compacted conversations can continue. Clarify how to merge optional provider settings with existing package overrides.

### Fixes

- unblock the weekly models.yaml refresh (#2479)
- request reasoning summaries for new OpenAI models (#2480)
- use LiteLLM's supports_reasoning for OpenAI summaries (#2481)
- qualify worker Web UI session links by cluster (#2487)
- keep queued prompts visible during active runs (#2489)
- preserve continuation state in compaction prompts (#2534)
- record v0.34.17 on main and push release refs atomically (#2535)
- Improve packaged and example compaction prompts to retain plan references, task progress, important changed files, decisions, and pending work across repeated summaries.

## 0.4.16 (2026-10-27)

### Fixes

- unblock the weekly models.yaml refresh (#2479)
- request reasoning summaries for new OpenAI models (#2480)
- use LiteLLM's supports_reasoning for OpenAI summaries (#2481)
- Update compaction prompts to preserve user requests and agent replies. Short requests and questions are quoted directly, while long exchanges retain key results, numbers, warnings, and recommendations with greatest weight on the latest turn.

## 0.4.15 (2026-10-16)

### Fixes

- prefer complete Responses tool-call arguments over deltas (#2412)

## 0.4.14 (2026-10-14)

### Features

- add user alias configuration for HTTP and A2A callers (#2389)

### Fixes

- keep tests off the developer's shared local NATS broker (#2371)
- let agents run the test suite inside harnx's sandbox (#2373)
- update dependency @ag-ui/client to v1.0.2 (#2379)
- run harnx-sandbox-run's integration tests and keep symlinked grants (#2378)
- keep each session's cancel fence to its own log (#2393)
- keep waking sandboxes alive against idle watcher (#2406)

## 0.4.13 (2026-10-06)

### Features

- let agents read and record their session's metadata (#2301)

### Fixes

- read session metadata from the stream leader (#2289)
- stop redelivering activations whose turn can't start (#2290)
- update assistant-ui (#2307)
- update dependency @assistant-ui/react-ag-ui to v0.0.63 (#2308)
- update dependency @assistant-ui/react-markdown to v0.14.18 (#2311)
- check changesets in CI and backfill skipped entries (#2325)

## 0.4.12 (2026-10-03)

### Fixes

- update dependency @ag-ui/client to v1.0.1 (#2276)
- keep NATS round trips out of the config lock (#2274)
- read the invocation journal from the stream leader (#2282)
- Keep delegation advice in generated tool metadata and failure responses instead of shared agent prompts. Deadline failures identify exhausted scope and ask for user confirmation before external continuation; local stops and repetition explain when a revised approach can continue.
- Update agent prompts to store issue references in plan metadata (`github_issue` paired with `github_owner_repo`, or `external_task_url`) instead of plan notes. Clio inspects structured metadata first when composing commit messages and preserves arbitrary task URLs or repo-qualified GitHub issue references. Retains legacy issue-note fallback and the `Issue: none` decline marker.

## 0.4.11 (2026-10-01)

### Features

- stop a model that streams the same text over and over (#2223)
- return partial results from failed tool calls (#2245)
- Bundled agents now list attachment_read in use_tools; orchestrators (atlas, sisyphus, daedalus), implementation specialists (apollo, athena, hephaestus, hermes, hestia, iris, peitho, plato), aristarchus, pytheas, zosimus, mnemosyne, and clio also get attachment_create. The coding package adds tool_servers/attachments.yaml and coder gets both tools.
- Update shipped agents to use GPT-6.1 Sol and Claude Sonnet 5.5. Add GPT-6.1 Sol request patches and high/max reasoning aliases to the model catalog.

### Fixes

- expose session-owned plan creation to planners (#2221)
- send lossless tool schemas and use OpenAI strict mode (#2267)
- Expose plan creation to Sisyphus and Daedalus, and guide them to use the returned session-owned plan URL.

## 0.4.10 (2026-09-30)

### Fixes

- download the docker job's archives in one retried call (#2212)

## 0.4.9 (2026-09-30)

### Features

- stop agents that keep repeating the same tool call (#2204)

## 0.4.8 (2026-09-30)

### Fixes

- Store plans in NATS JetStream KV and identify plans, tasks, notes, and dependencies with canonical `cid:plan:` URLs.

#### feat: add native harnx-attachment-tools server for cid: URL read/create

Implements PR4 of the NATS attachments & plans architecture:

- New `harnx-attachment-tools` crate with two tools:
  - `attachment_read(url, ...)`: Read media blobs with truncation params
    matching fs.read (head_lines, tail_lines, offset, limit, max_output_bytes,
    grep). Returns image blocks for image MIME types, truncated text for text
    types, and is_error for non-displayable binary content.
  - `attachment_create(content, mime_type)`: Create text attachments in the
    NATS object store. Requires caller session identity; returns is_error
    when invoked via MCP stdio/HTTP bridges without context.

- Both tools touch session activity on the attachment owner.
- NATS-only access: no filesystem, no network fetch.
- Port 3007 for MCP HTTP listener (next in sequence after fetch's 3006).

Tests cover attachment creation, cross-session reading, image reading with
truncation, and missing-context error handling.

## 0.4.7 (2026-09-28)

### Features

- drive session status from AG-UI events and remove polling (#2125)

### Fixes

- support Claude Opus 5.5 requests and effort levels (#2132)
- update assistant-ui (#2141)
- update dependency @assistant-ui/react-markdown to v0.14.17 (#2144)
- update dependency @assistant-ui/react-ag-ui to v0.0.62 (#2143)
- include harnx-mcp-remote in release artifacts (#2156)

## 0.4.6 (2026-09-25)

### Fixes

- format tool calls in session dumps (#2100)
- install rustls crypto provider before startup TLS (#2105)

## 0.4.5 (2026-09-25)

### Features

- add native harnx-exa-tools server for Exa web search (#2079)
- Update the example agents to use Claude Opus 5.5 and GPT-6 Sol and Luna while retaining GPT-5.6 Terra. Make Opus 5.5 Atlas's primary model and retain Gemini 3.8 Flash as its first fallback.

### Fixes

#### feat: add native harnx-exa-tools server, replacing the npx exa-mcp-server dependency for web search (#1269)

Ports the two default-enabled tools of the external TypeScript `exa-mcp-server`
(`web_search_exa`, `web_fetch_exa`) to a native Rust toolset server, following the
`harnx-grep-tools` precedent. The `coding` and `pantheon` package `exa.yaml` configs
now run `harnx-exa-tools` directly instead of bridging to `npx exa-mcp-server`, so web
search no longer needs Node.js.

#### feat: add native harnx-fetch-tools server, replacing the npx mcp-fetch-server dependency for URL fetching (#2080)

Ports the six fetch tools (`fetch_html`, `fetch_markdown`, `fetch_txt`, `fetch_json`,
`fetch_readable`, `fetch_youtube_transcript`) from the external TypeScript
`mcp-fetch-server` to a native Rust toolset server, following the `harnx-exa-tools`
precedent. The `coding` and `pantheon` package `fetch.yaml` configs now run
`harnx-fetch-tools` directly instead of bridging to `npx mcp-fetch-server`, so
fetching no longer needs Node.js.

New security features:
- Blocks private IP connections by default (SSRF protection) for all fetch operations,
  covering initial connections and every redirect hop.
- Pass `--allow-private-ip` to disable SSRF protection when needed.
- Uses harnx smart-truncation params (`head_lines`, `tail_lines`, `max_output_bytes`)
  while maintaining backward compatibility with upstream's `max_length`/`start_index`.

## 0.4.4 (2026-09-24)

### Fixes

- speed up macOS binary builds (#2081)

## 0.4.3 (2026-09-24)

### Fixes

- limit Linux ARM build resource use (#2077)

## 0.4.2 (2026-09-23)

### Fixes

- restore Windows x86 and Web UI assets (#2073)

## 0.4.1 (2026-09-23)

### Fixes

- support Agent Sandbox v1 APIs (#2067)

## 0.4.0 (2026-09-22)

### Breaking Changes

- HARNX_INSTANCE_ID is now HARNX_SERVER_SCOPE. It is set
automatically in normal use; set it explicitly only when deploying tool
or hook servers independently of a worker.

* feat(worker): add --manage-servers instead of inferring topology from the cluster key

Three gates decided whether the worker launches its own tool and hook
servers by comparing the cluster key to __local__, so pointing a worker at
any other cluster silently left it with no tools and no hooks. Make it an
explicit flag and let a worker discover independently deployed servers
under a configured scope.

Also fixes two silent-degradation gaps from the previous task's review:
a failed NATS tool-registration discovery now logs a warning naming the
scope instead of vanishing, and two comments describing a worker-owns-this
framing the project discarded (a scope can belong to an independently
deployed set with no worker at all) are reworded.

* fix(worker): skip local NATS resolution when there is nothing to spawn

start_local_tool_servers had no servers.is_empty() short-circuit, unlike
start_global_hooks's hooks.entries.is_empty() check, so a manage_servers
worker with nothing configured still resolved a local NATS server (and,
with no broker address handed down, spawned a real shared nats-server
child) on every call. agent_hook_start_config had the same gap at the
per-activation level: it ran the identical resolution once per turn
regardless of whether the active agent had any hooks to launch.

Add the missing empty checks, mirroring the hooks path. This is what was
driving the stress-run flakiness in unrelated tests that switched to

### Features

- introduce AgentEvent::SubAgent for structural routing (#1233)
- add natural-writing style guidance to agent prompts (#1249)
- route local front-ends to worker via shared NATS broker (#1250)
- add instance-scoped tool servers over NATS with time pilot (#1274)
- generalize tool-server bootstrap with config-driven lifecycle (#1284)
- add native harnx-vercel-grep-server MCP server (#1277)
- migrate fs and bash MCP servers to run bridged over NATS (#1299)
- migrate sub-agents to NATS agent sessions and delete ACP (#1306)
- convert fs to a toolset server and rename to harnx-fs-tools (#1310)
- add core hooks-over-NATS infrastructure and dual dispatch (#1314)
- launch and dispatch hooks over NATS (#1324)
- remove inline hook dispatch and migrate proxy-auth to NATS (#1325)
- make hook config command-only with supervisor nonces (#1224) (#1330)
- convert bash/plans/grep servers to native NATS toolsets (#1224) (#1339)
- harmonize fs and bash allowlists and deprecate roots (#1224) (#1343)
- propagate tool _meta over bridge, relocate shared utils, fix release.yaml (#1224, #1349) (#1352)
- remove direct MCP path (McpManager + mcp_servers/), delete harnx-mcp (#1224) (#1353)
- split the NATS worker into its own harnx-worker binary (#1401)
- run tool and hook servers as independent deployments (#1415)
- reconcile repository knowledge (#1460)
- standardize log outputs across all binaries (#1461)
- make one-shot prompts explicit (#1496)
- add frontend-affine local NATS workers (#1508)
- add shell command template support for MCP tools (#1546)
- add canonical NATS session metadata (#1545)
- make agent handoffs durable and monitor sub-agents (#1552)
- support embedded jaq expressions (#1567)
- add OpenTelemetry distributed tracing (#1577)
- retain tool-observed execution context (#1580)
- add opt-in Prometheus metrics endpoint (#1558) (#1593)
- add --healthz-addr readiness endpoint to server binaries (#1614)
- report per-invocation progress (#1619)
- wait for pull request stability (#1624)
- add cached-token cost accounting (#1637)
- add per-invocation timeout and token budget controls (#1644)
- emit canonical provider label on LLM metrics (#1749)
- regenerate session titles mid-loop during tool execution (#1754)
- add ChatGPT subscription auth via Codex client (#1769)
- add Kubernetes sandbox tool gateway (#1793)
- refresh agent models and complete provider fallbacks (#1806)
- make advisory events durable and unify HITL handling (#1797)
- make session cancellation durable and hierarchical (#1817)
- add connection coordinator and test suite (#1841)
- harden retry and timeout policy (#1851)
- replace the execution-control gate with log-fenced interruption (#1949)
- move session garbage collection into worker daemon (#2000)
- support remote agent@cluster agents (#1999)
- ship Web UI assets to container deployments (#1998)
- support the WebSocket transport for mTLS-gated load balancers (#2022)
- restore Bedrock catalog coverage and adopt Kimi K3 (#2027)
- add HARNX_NATS_SERVER cluster-client mode (#2028)
- let a client name the model catalog it inherits (#2030)
- Teach Clio to report an existing pull request's link and status after pushing, falling back to a compare link only when the branch has no open pull request.
- Daedalus can read GitHub issues/PRs and Jira via scoped command-template tools without shell access
- Keep PR delivery sessions active while waiting for the pull request and its checks and review activity to stabilize. Also allow GitHub command templates to use `GITHUB_TOKEN` and let Jira templates access local keychain credentials.
- Replace append-only solution capture with evidence-backed repository knowledge retrieval and reconciliation.

#### Refresh package agent models by workload and provide Gemini, Claude, Codex,

OpenAI API, and non-Anthropic Bedrock fallbacks for every agent, including
compaction. Prefer Codex immediately before the equivalent OpenAI API model.

Use GPT-6 Astra at maximum effort for Oracle and Plato, with Claude Fable 5.1
as their Claude alternative. Move Atlas and general Gemini workers to Gemini
3.8 Flash, keep Opus 4.8 for Sisyphus and Daedalus, and use cheaper models for
routine work and compaction. No package agent selects newer Opus versions.

Package-qualified OpenAI-compatible clients now inherit shared provider model
metadata. Add the Bedrock GLM/MiniMax and direct Gemini 3.8 entries, and generate
Astra/Fable reasoning aliases with the required request settings. Preserve
Gemini function-call IDs through tool-result replay and configure Fable 5.1
to tolerate thinking invalidated by conversation compaction. Packages
require harnx 0.34.0 or a development build containing these changes.

#### Add natural-writing style guidance to agent prompts to reduce AI-tell phrasing in code comments, documentation, commit messages, and PR text (#1248).

- New shared prompt fragment `agents/shared/natural-writing.md`, wired into the prose-writing pantheon agents (peitho, clio, mnemosyne, aristarchus, atlas, daedalus, sisyphus, and the coder specialists).
- Inline `## Natural Writing` section added to the `coding` package coder prompt.

### Fixes

- resolve title agent at top level for package agents (#103) (#1164)
- surface background title-generation failures for broken agents (#1172)
- accept content param, reject unknown params, and nest plans as GitHub sub-issues (#1181)
- set require_max_tokens for adaptive-only Opus base models (#1238)
- apply agent variable defaults to restored sessions (#1258)
- update dependency @assistant-ui/react to v0.14.28 (#1270)
- update dependency @assistant-ui/react-markdown to v0.14.7 (#1272)
- update dependency @assistant-ui/react-ag-ui to v0.0.46 (#1271)
- update dependency @assistant-ui/react-syntax-highlighter to v0.14.3 (#1273)
- update dependency @assistant-ui/react to v0.14.29 (#1300)
- update dependency @assistant-ui/react-markdown to v0.14.8 (#1302)
- update dependency @assistant-ui/react-ag-ui to v0.0.47 (#1301)
- update dependency @assistant-ui/react-syntax-highlighter to v0.14.4 (#1303)
- update dependency @assistant-ui/react to v0.15.0 (#1304)
- update dependency @assistant-ui/react to v0.15.1 (#1313)
- update dependency @assistant-ui/react-ag-ui to v0.0.49 (#1327)
- wire tool discovery and restore package tool-naming (#1360)
- dispatch SessionStart from the worker and drop SessionEnd (#1369)
- surface worker turn failures instead of hanging the client (#1371)
- name the unsupplied variable instead of failing to render (#1372)
- unblock local worker startup and run hook commands as argv (#1376)
- install a logger in spawned server processes (#1377)
- report failing request patches and fix the effort aliases (#1378)
- stop passing the worker's NATS identity to wrapped servers (#1379)
- update dependency @assistant-ui/react to v0.15.2 (#1380)
- update dependency @assistant-ui/react-ag-ui to v0.0.50 (#1383)
- update dependency @assistant-ui/react to v0.15.4 (#1384)
- grant allowlist paths as written, resolve only when checking (#1386)
- move to the useAui hooks in assistant-ui 0.15 (#1393)
- decouple Command.name from usage hints to fix tab completion (#1201)
- update dependency @assistant-ui/react to v0.15.5 (#1407)
- update dependency @assistant-ui/react-ag-ui to v0.0.51 (#1408)
- update dependency @assistant-ui/react to v0.15.8 (#1411)
- update dependency @assistant-ui/react-markdown to v0.14.9 (#1412)
- update dependency @assistant-ui/react-ag-ui to v0.0.52 (#1418)
- update dependency @assistant-ui/react to v0.15.9 (#1417)
- update dependency @assistant-ui/react-markdown to v0.14.10 (#1422)
- update dependency @assistant-ui/react-ag-ui to v0.0.53 (#1421)
- update dependency @assistant-ui/react-syntax-highlighter to v0.14.5 (#1423)
- update dependency @assistant-ui/react to v0.15.12 (#1424)
- update dependency @assistant-ui/react to v0.15.13 (#1432)
- load sessions from NATS (#1430)
- stop update_models regenerating the broken effort patches (#1427)
- publish advisories in emission order (#1444)
- let the shared local server pick its own port (#1442)
- reap nats-server on startup failure and stop blocking the runtime (#1440)
- flush queued advisories before reporting a turn's outcome (#1443)
- align assistant UI dependencies (#1452)
- update dependency @assistant-ui/react to v0.15.14 (#1454)
- update dependency @assistant-ui/react-ag-ui to v0.0.54 (#1455)
- persist local sessions exclusively in NATS (#1451)
- make web asset setup reliable and concise (#1475)
- update dependency @ag-ui/client to v0.0.58 (#1479)
- keep managed servers alive across thread retirement (#1477)
- restore custom markdown rendering for tool calls (#1487)
- finalize events after complete agent turns (#1490)
- expose sub-agent session tools (#1492)
- harden sub-agent tool registration (#1494)
- harden model resolution and local worker reuse (#1497)
- abort orphaned turn task on session actor drop (#1502)
- stop the worker re-feeding a turn its own user messages (#1506)
- update dependency @assistant-ui/react to v0.15.15 (#1511)
- update dependency @assistant-ui/react-markdown to v0.14.11 (#1512)
- preserve compacted message order (#1513)
- prevent terminal probes from stopping workers (#1518)
- update dependency @assistant-ui/react-ag-ui to v0.0.56 (#1524)
- synchronize concurrent clients reliably (#1526)
- update dependency @assistant-ui/react to v0.15.16 (#1523)
- clean up stale direct MCP references (#1530)
- update dependency @assistant-ui/react-markdown to v0.14.12 (#1532)
- regenerate provider-owned model aliases (#1533)
- recover workers after local broker exit (#1538)
- persist session attachments in object storage (#1556)
- clear activity from durable turn end (#1562)
- refresh tools after server activation (#1574)
- recover queued multi-round turns (#1575)
- preserve leased tool calls for observers (#1578)
- initialize local metadata during discovery (#1581)
- clean up agent routes after turns (#1590)
- recover activation stream after broker stalls (#1594)
- update dependency @ag-ui/client to v0.0.59 (#1598)
- use lease-backed subagent liveness (#1599)
- show sub-agent session notes (#1608)
- update dependency @assistant-ui/react to v0.15.17 (#1612)
- update dependency @assistant-ui/react-ag-ui to v0.0.57 (#1616)
- update dependency @assistant-ui/react-markdown to v0.14.13 (#1617)
- keep CA temp dir alive for full proxy lifetime (#1623)
- widen transcript area and switch to divider message layout (#1632)
- route worker tool approvals to confirmation modal (#1638)
- recover stalled local workers (#1639)
- propagate malformed OpenAI responses tool arguments (#1643)
- show sub-agent prompt tool final reply in parent transcript (#1645)
- print Web UI URL on startup (#1650)
- fix agent handoff confirmation rendering and turn routing (#1653)
- use canonical agent name in subagent tool call templates (#1654)
- render tool name and arguments for command templates (#1660)
- map native toolset errors to recoverable instead of fatal (#1661)
- sync multi-client busy state and trailing tool calls (#1663)
- update dependency @assistant-ui/react-ag-ui to v0.0.58 (#1699)
- update dependency @assistant-ui/react-markdown to v0.14.14 (#1702)
- update dependency @assistant-ui/react to v0.15.18 (#1698)
- gate Renovate updates with Mergify (#1745)
- use short session IDs for sub-agent and handoff sessions (#1748)
- suppress replica count warning when requested equals current (#1755)
- grant exec on the Corepack cache by default (#1766)
- record sub-agent session ID durably on delegation start (#1768)
- honor default() filter in tool templates on error results (#1779)
- show full tool result in transcript detail view (#1781)
- normalize token usage output to single per-turn line (#1784)
- accept successful streams without a content type (#1808)
- prevent incompatible reasoning signatures when switching providers (#1816)
- address durable session review follow-ups (#1819)
- prepare pinned pnpm from web project (#1836)
- scope tool discovery cache by execution (#1840)
- bound NATS discovery cache growth (#1846)
- recover sessions after unconfirmed interrupts (#1849)
- recover active sessions across local broker failover (#1857)
- recover sub-agent progress and keep cancellation responsive (#1864)
- wait indefinitely for TUI tool approval (#1870)
- recover durable tool invocations after restart (#1875)
- bootstrap native pnpm before invoking sandbox shim (#1892)
- surface server-side run failures (#1899)
- prevent session transcript name collisions (#1894)
- update dependency @assistant-ui/react-ag-ui to v0.0.59 (#1912)
- update dependency @assistant-ui/react to v0.15.19 (#1907)
- update dependency @assistant-ui/react-markdown to v0.14.15 (#1913)
- stop leaking llama-server processes on exit (#1916)
- restore terminal title updates during a session (#1974)
- run the interrupt request on its own task (#2007)
- decide interrupts from the log's last entry (#2015)
- say why the local worker never became ready (#2020)
- stop frontend/worker broker split for local sessions (#2031)
- update dependency @assistant-ui/react-ag-ui to v0.0.60 (#2040)
- update dependency @assistant-ui/react-syntax-highlighter to v0.14.6 (#2044)
- update dependency @assistant-ui/react-markdown to v0.14.16 (#2042)
- Add embedded jaq expressions to the generic hook server, use them for concise tool-confirmation examples, and require approval before Daedalus hands a plan to Atlas.
- Replace filesystem roots and per-tool extra path flags with shared explicit allow paths and opt-in batches. Existing tool-server YAML and sandbox-run invocations must migrate to the new flags and environment variables.

#### Convert the pantheon and coding `bash.yaml` proxy-auth hooks to the command-only

config model. Hook entries now specify only `command` (plus optional
`status_message` and `async`); the native `harnx-proxy-auth` hook self-declares
its event and matcher, so those fields are no longer set in the package config.

## 0.3.4 (2026-07-23)

### Features

#### chore(pantheon): update agent default models to latest versions

Refresh the default `model:` (and `model_fallbacks`) for Pantheon agents to the
latest model IDs:

- OpenAI `gpt-5.4`/`gpt-5.5` → `gpt-5.6-sol` (light/mid reasoning) or
  `gpt-5.6-terra` (heavy critics/orchestration).
- Anthropic `claude-sonnet-4-6` → `claude-sonnet-5`.
- Gemini flash tier `gemini-3-flash-preview`/`gemini-3.5-flash` →
  `gemini-3.6-flash` (GA).
- Gemini lite tier `gemini-3.1-flash-lite` → `gemini-3.5-flash-lite` (GA), used
  by the compaction agents.

Also adds `gemini-3.6-flash` and `gemini-3.5-flash-lite` as curated entries in
`crates/harnx/models.yaml` ahead of their publication in the LiteLLM registry.

Agents already on current models (`claude-opus-4-8`, `gemini-3.1-pro-preview`,
`bedrock:zai.glm-5`) are unchanged.

### Fixes

- include failing expression and input kind in runtime error logs (#1088)
- forward model errors via harnx:error meta instead of plain text (#964) (#1128)

## 0.3.3 (2026-07-21)

### Features

- bring web UI to TUI parity with GFM markdown and collapsible tool cards (#1031)
- fix and harden hook-based auth injection (Jira/GitHub) + startup handshake (#1050)
- render system prompt at request time with tool and model awareness (#1055)
- add automatic LLM-driven session title generation (#1069)
- add cross-process file locking for local sessions (#1077)
- implement agent handoff for Web UI and NATS worker (#1109)
- serialize concurrent file mutations to prevent corruption (#1122)

### Fixes

- only prefetch selector-matching MCP servers at agent init (#1029) (#1030)
- overhaul transcript history navigation seq mapping (#1032)
- emit streamed notifications in order, not per-chunk tasks (#1038)
- sandboxed acli auth — write synthetic token as YAML !!binary (#1052)
- update dependency @assistant-ui/react to v0.14.27 (#1105)
- update dependency @assistant-ui/react-ag-ui to v0.0.45 (#1106)
- update dependency @assistant-ui/react-markdown to v0.14.6 (#1107)

## 0.3.2 (2026-07-09)

### Features

- add unified error handling for streaming events across LLMs (#908)
- add static remote agent catalog to cluster configuration (#929)
- achieve remote agent tool parity and fix thin-client N… (#930)
- implement remote session enumeration protocol (#938)
- wire remote control surface for agent@cluster (#915) (#956)
- add opt-in background GC for remote sessions (#960)
- implement AG-UI protocol server support (#966)
- add AG-UI follow-up features and fixes (#1005)

### Fixes

- prevent infinite loops and panics in scrolling widget rendering (#907)
- use leader-authoritative read for mid-turn injection decision points (#917) (#928)
- resize height cache instead of underflowing when items shrink (#952)
- don't restore the panic hook while unwinding (#954)
- surface mid-stream streaming LLM errors instead of stopping silently (#963)
- keep transcript visible after compaction (#904) (#967)
- forward EXA_API_KEY through the sandbox for the exa MCP server (#973)
- Fix the Exa MCP server so web search works when `npx`/`node` is wrapped by a harnx sandbox. The configs previously set `EXA_API_KEY: "$EXA_API_KEY"`, but harnx does not expand `$VAR` in MCP `env:` values and the sandbox scrubs the child environment — so the server received no usable key and returned `API key must be provided`. They now use `HARNX_BASH_ENV_PASSTHROUGH: EXA_API_KEY`, which `harnx-sandbox-run` honors to forward the real host value. Also documents both footguns (literal `env:` values; sandbox env stripping) in the configuration guide, environment-variables, sandbox-run, and FAQ docs.

## 0.3.1 (2026-06-23)

### Fixes

- allow file-ioctl on macOS so TUIs can enter raw mode (#897)

## 0.3.0 (2026-06-20)

### Breaking Changes

- derive client name from filename stem and ignore in-file name field (#824)

### Features

- auto-whitelist Go caches and support arbitrary $VAR expansion (#800)
- add llama-server LLM provider for local GGUF models (#817)
- support per-model GGUF configuration and HuggingFace auto-download (#821)
- view compaction result details (#828)
- auto-whitelist Homebrew prefix and fix /usr/local defaults (#831)
- externalize image attachments to content-addressed files (cid refs) (#843)
- flattened-text summarization keeping recent turns verbatim (#846)
- harnx_agent_session_history_read tool (#851)
- configurable keep-recent/truncation knobs on the compaction agent (#857)
- instrument the intermittent OOM (#842) with a memory watchdog (#864)
- add automatic session garbage collection and cleanup (#868)
- implement provider-side upload-by-reference for attachments (#871)
- grant session-history tool to compaction-enabled agents (#879)
- add info agent and info session commands to CLI and TUI (#886)

### Fixes

- install over running binaries without ETXTBSY (#798)
- scope managers to package on async agent activation (#826) (#832)
- stop leaking unfiltered tool list into agent system prompt (#863)
- preserve whitespace-only streaming chunks (#867)
- append-mode log file (#880) + heap-usage guard for the #842 OOM (#881)
- Grant the `harnx_agent_session_history_read` tool to every bundled agent configured with a `compaction_agent`, so they can search their pre-compaction session history after a compaction.

## 0.2.4 (2026-06-10)

### Fixes

- remove side borders from transcript detail viewer (#779)
- deduplicate streamed text and repeated final message (#784)
- isolate concurrent sub-agent session prompts (#783) (#787)
- resolve package-relative agent delegation naming (#788)
- only initialize MCP servers whose tools match use_tools (#793)

## 0.2.3 (2026-06-09)

### Features

- add opt-in Streamable HTTP transport for time and plans MCP servers (#706)
- improve bash exec output markdown formatting (#716)
- support project-root pseudo-vars and tilde in paths (#720)
- isolate Linux sandbox from host keyring and restore acli via proxy (#769)

### Fixes

- harden default whitelist with least-privilege split (#735)
- make cleanup test deterministic on Windows (#760)
- show session compaction in transcript instead of stdout spinner (#778)

## 0.2.2 (2026-05-29)

### Features

- add --env sentinel env vars for bash tool calls (#672)
- automate models.yaml updates via LiteLLM registry (#678)

### Fixes

- rename .changesets to .changeset so knope consumes them (#688)
- don't request roots from clients lacking the capability (#692)
- ingest LiteLLM bare-keyed first-party models (#696)

## 0.2.1 (2026-05-27)

### Features

- add automatic background cleanup of inactive plans (#656)
- add shebang support for non-bash interpreters (#659)

### Fixes

- propagate errors for invalid jq expressions in package patches (#651)
- remove duplicate gemini-3.1-flash-lite entries in provider catalogs (#663)

## 0.2.0 (2026-05-25)

### Breaking Changes

- remove all default session related features and configurations (#477)

### Features

- built-in MCP servers, roots support, REPL tool management (#31)
- support Anthropic OAuth tokens with Bearer auth for Claude client (#89)
- file-sourced agent variables, prompt cleanup, and comprehensive docs (#96)
- add `harnx-mcp-todo` as a file-based todo management MCP server (#112)
- add `exa` and `wet` MCP servers for enhanced web search and ext… (#118)
- add support for plan association and management in `harnx-mcp-todo` (#132)
- session name templates, session resilience, and REPL improvements (#134)
- improve tool result display formatting with audience-based filtering (#142)
- add idle-aware timeout, propagate all session updates, improve truncation hints (#146)
- display token usage after LLM responses and in spinner (#157)
- show agent name and session ID in spinner, usage line, and initial prompt (#164)
- replace use_tools matching with glob patterns (#165)
- show sub-agent activity, tool calls, and token usage in REPL (#166)
- support Gemini 2.0 thought signatures and thinking blocks (#172)
- add key, dependencies fields and plan_get_todo tool (#174)
- append-only session logging with always-save default (#225)
- model fallback and retry with exponential backoff (#261)
- submit pending message after tool round (#267)
- replace convert_time with flexible timestamp conversion utility (#279)
- persist compaction_agent in session logs for customizable context compression (#288)
- update built-in models list with new models and remove deprecated ones (#284)
- honour server Retry-After hint in 429 responses (#329)
- MiniJinja templating for system prompts (#344)
- MiniJinja templating for MCP tool call/result display (closes #340) (#349)
- add git-backed local history and rollback (#353)
- restrict and curate child process environment (#381)
- improve sandboxing and tilde expansion (#376) (#377) (#379) (#388)
- markdown rendering for tool templates and assistant messages (#389)
- indicate result truncation in tool summaries (#338)
- unify exec/spawn/wait/terminate response metadata fields (#401)
- render history diffs as syntax-highlighted markdown (#402)
- expand default sandbox paths for common toolchains (#405)
- implement parallel tool call dispatch via two-phase model (#411)
- implement Session History Editing Phase 2 (#428)
- improve tool call display and output appearance (#429)
- transcript detail view and navigation fixes (#442)
- improve session management and enforce mandatory selection (#456)
- add transcript navigation UX and fullscreen browsing mode (#460)
- replace harnx-mcp-todo with harnx-mcp-plans (#462)
- replace browsing mode detail panel with full transcript view (#465)
- print session resume instructions on exit (#417) (#464)
- markdown table rendering with widget architecture and render cache (#351) (#486)
- add package management system and runtime integration (#490)
- add word wrap and multi-line row support to markdown tables (#495)
- surface hook-blocked tool calls in TUI transcript (#356) (#496)
- open agent/session picker for bare .agent/.session commands (#508)
- add insert and re_replace tools (#511) (#514)
- add surgical editing and unified diff output (#516)
- add env parameter to bash_exec and bash_spawn (#534)
- add hook mutation support for tool calls (#537)
- add scripted GIF rendering for TUI and web UIs (#541)
- support pulling packages from private OCI registries (#543)
- add AWS credential chain support to Bedrock provider (#545)
- support show_timestamps and show_sequence_numbers in config.yaml (#555)
- add pantheon and coding example agent packages (#547)
- add harnx-aws-creds for AWS container credential injection (#560)
- add harnx-proxy-auth persistent hook for GitHub authentication (#567)
- Add hooks configuration to MCP server configs (#578)
- support client patching from packages (#583)
- add Kubernetes credentials gateway hook (#598)
- add stdio MCP proxy with tool hook interception (#607)
- add MCP server mode to harnx-aws-creds and harnx-proxy-auth (#617)
- add gemini-3.5-flash and gemini-3.1-flash-lite to model registry (#645)

### Fixes

- Remove unused dead code (#3)
- update in-memory agent name after save (#62)
- improve unresolved patch variable error message with actionable guidance (#88)
- update rust crate inquire to 0.9.0 (#111)
- update rust crate fancy-regex to 0.17.0 (#109)
- update rust crate schemars to 0.9 (#121)
- update rust crate scraper to 0.26.0 (#124)
- set stdin to null to prevent command hangs (#158)
- improve streaming output chunk boundaries (#191)
- correct transcript scrolling when content is wrapped (#202)
- update rust crate ratatui-textarea to 0.9.0 (#209)
- persist exec output logs for recovery (#218)
- isolate spawned bash processes in groups/jobs (#219)
- enable word wrap on input textarea (#223)
- update rust crate reqwest to 0.13.0 (#114)
- update rust crate bincode to v3 (#127)
- persist sub-agent sessions to disk (#235)
- stabilize status output and attachment transcript (#239)
- sync shell completions with current CLI (#244)
- support batch embeddings (#241)
- update rust crate reedline to 0.47.0 (#113)
- add support for flattening `nullable` schemas in JSON conversion (#254)
- preserve semantic transcript events and surface nested delegated tool calls (#253)
- fix shift key and key repeat in kitty terminal (#251) (#257)
- fix session handoff output ordering in transcript (#262)
- eliminate sub-agent activity duplication and rendering artifacts (#270)
- preserve model_fallbacks in sessions (#273)
- show attachments in transcript on direct submit and dot-command (#237) (#275)
- Up/Down arrow keys navigate history only when input is blank or in preview mode (#281) (#304)
- persist tool calls and results as separate log entries (#308)
- persist sessions to agent-scoped directory (#323)
- fix scroll dead-zone and tall-item content clipping (#264) (#325)
- anchor front-matter regex and propagate YAML parse errors (#56) (#327)
- echo thinking block + signature on multi-turn tool calls (#328) (#330)
- correct lines_above for partial-bottom tall items so scroll moves the right way (#333)
- write response_text before forwarding to close prompt-task race (#341)
- fix input token count missing cache_creation_input_tokens (#337)
- populate shared_variables before session render and report undefined variable (#346)
- echo thinking blocks on streaming multi-turn tool calls (#347) (#348)
- resolve flakiness in nested sub-agent activity test (#370)
- drain forwarder before teardown to stop dropping nested events (#378)
- propagate session/cancel to nested sub-agents on Ctrl-C (#358) (#382)
- drop empty-key dotfile lines and extend allowlist for Windows (#383)
- render MCP MiniJinja templates in TUI and CLI tool events (#386)
- surface MCP startup errors with stderr context in TUI (#394)
- show history diffs in tool output (#398) (#399)
- guard against divide-by-zero in need_rows_local when columns=0 (#409)
- don't treat 4+-space-indented backticks as code fences (#408)
- handle CTRL-C and CTRL-D in non-TUI terminal mode (#413)
- CodeRabbit auto-fixes for PR #405 (#412)
- agent/session picker — filter, correct sessions, ESC new session (#439)
- lazy-discover tracked repos so edit diffs survive empty initial_roots (#443)
- use triple-tick code fences for bash tool call display (#445)
- suppress blank diff blocks when no files changed (#444) (#447)
- use short IDs for sessions created via use_session(None) (#459)
- ESC, Ctrl+C, and Ctrl+D now exit pickers (#467) (#468)
- correctly serialize tool-call rounds in session rewrite (#471)
- track I/O task JoinHandle to detect unexpected subprocess exit (#71) (#488)
- sort session picker by last updated time instead of created time (#504)
- scroll history into view on first navigation press (#509)
- resolve duplicate exit_session call preventing resume hint (#522)
- grant write access to /dev/shm on Linux for Chrome/Puppeteer (#529)
- change bash_spawn display from `> command` to `$ command &` (#552)
- include package agents in picker and add harnx-pkg binary (#574)
- CodeRabbit auto-fixes for PR #574 (#576)
- preserve package-scoped qualifier when loading agents from CLI (#584)
- strip package namespace prefix from env var lookup (#614)
- prevent $HOME exposure via write-path ancestor walk and over-broad roots (#619, #503) (#620)
- .info session no longer dumps session transcript (#627)
- use_tools whitelist bypassed in select_tools (#624) (#631)
- proxy auth hook misses host for tunnelled HTTPS requests (#629)
- list individual tools instead of toolset aliases and wildcards in package agents (#638)
- suppress noisy sandbox-run log for non-existent paths (#643)
- extract knope sync command to a shell script (#650)
