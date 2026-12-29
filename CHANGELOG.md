# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## 0.37.6 (2026-12-29)

### Features

- serve the review tools over MCP on stdio and add a wait command (#3727)
- run harnx in the Orca IDE by standing in for OMP (#3797)
- extend self-compaction to Daedalus, Sisyphus, Coeus and Techne (#3799)
- reopen the harnx session when Orca restarts a terminal (#3801)
- follow a session from another process (#3813)
- add the harnx-review plugin for Claude Code and Codex (#3811)
- `harnx list sessions --json` lists sessions as JSON for scripts. Each entry has the agent, session ID, title, last activity, parent session and the folder the session last worked in.
- Add repeatable `--tool-call-patch <JAQ>` to `harnx-openapi-tools`. Patches rewrite a call's arguments before they're validated and encoded, so agents can send plain fields that become the wire format an API needs. A failed patch returns `patch_error` and sends no request.
- `harnx-openapi-tools` accepts repeatable `--tool-result-patch <JAQ>` expressions that drop or rewrite fields of new responses before results are sized, previewed, stored as attachments or journaled. Call arguments are still journaled as sent. While any is configured, the server withholds HTTP error bodies for every operation, and a failing patch returns a `patch_error` with the original status instead of the response.
- `harnx prompt --tui` opens the TUI and sends the prompt as the first message. Add `--draft` to leave it in the composer instead, and `--session-file PATH` to keep the open session's agent and ID in a file for the program that started harnx. A new example script uses these to run harnx in the Orca IDE, with your harnx agents in Orca's model menu, your harnx sessions in its session history, and the same session after Orca restarts a terminal; `docs/orca.md` explains the setup.
- `harnx-review --mcp-stdio --store files` serves the review tools to MCP clients such as Claude Code and Codex, with no NATS broker. Agents can link reviews of pushed branches and of plans held in local files, and answer the comments. Plan files must be in the directory the server was started in or one named with `--plan-dir`. `harnx-review wait` waits for the user to submit a review and prints the feedback.
- Frontends built on `harnx-runtime` can register a listener on a session and follow the session from another process. Workers send a small notice to the new `HARNX_SESSION_NOTICES` stream whenever they start running a session that has a listener, and the new `SessionFollower` reads a session from a saved position. Nothing listens or follows by itself, and sessions without a listener are unaffected. Upgrade the workers before registering listeners, because older workers send no notices. If your NATS users have restricted permissions, both the workers and the listening process need access to that stream: `docs/nats/storage.md` lists the subjects.
- Web links in the TUI are clickable in terminals that support OSC 8 hyperlinks, in rendered Markdown and in the `→` rows below messages, tool results and documents. Harnx adds no hyperlinks in tool approval dialogs, because a link's text could hide where it goes. Your terminal may still detect a URL shown there and make it clickable. Some terminals need a modifier, such as Shift+click in Kitty and WezTerm or Cmd+click in iTerm2. The `→` rows no longer cut off long URLs: they wrap at the edge of the screen without added spaces, so terminals that detect URLs themselves get the whole link too.
- Pasting an image into the TUI from Orca attaches it to your next message. Orca pastes a clipboard image as the path of a temporary file, which agents often couldn't read. The TUI now attaches the image whenever a paste contains only absolute paths of existing PNG, JPEG, WebP or GIF files.

### Fixes

- update assistant-ui (#3753)
- update dependency @ag-ui/client to v1.0.7 (#3755)
- update dependency @assistant-ui/react-markdown to v0.14.29 (#3759)
- update rust crate a2a_lf to v0.4.4 (#3760)
- update rust crate a2a_pb to v0.4.1 (#3763)
- update rust crate a2a_server_lf to v0.6.1 (#3767)
- read plan files through directories opened at startup (#3792)
- The web UI error banner now clears request, run and compaction errors once the session recovers. A request or stream error, such as an HTTP 503 while attaching, clears when a later request starts successfully. A run error stays visible across idle refreshes and clears when a later run starts producing output. A compaction error clears when another compaction starts or completes. Session history warnings stay until you act or switch sessions, and no longer hide other errors. If a later run finishes before the web UI attaches, the earlier run error stays visible until new output arrives, you act, or you switch sessions.
- Orca now shows interrupted and failed turns as interrupted. It ignored the status harnx sent for them before, so the previous status stayed in place.
- Claude Code and Codex can install a `harnx-review` plugin from this repository, to review pushed branches and plan files in a browser without harnx or NATS. In Claude Code, run `/plugin marketplace add dobesv/harnx` and `/plugin install harnx-review@harnx`; in Codex, run `codex plugin marketplace add dobesv/harnx` and `codex plugin add harnx-review@harnx`. Then ask the agent to set up harnx-review. In local mode, `harnx-review` now reads the GitHub token from `harnx-review/github-token` in your config directory (`~/.config` on Linux) when neither `--github-token-file` nor `HARNX_REVIEW_GITHUB_TOKEN_FILE` is set. A `--plan-dir` that doesn't exist is now skipped with a warning instead of stopping startup.
- `harnx-review` with `--store files` reads plan files through the allowed directories as they were when the server started, so a directory later put at the same path isn't read; restart the server after moving or recreating one. `--plan-dir` now needs only `--store files`, not `--mcp-stdio`. With `--mcp-stdio`, many small writes to stdin can no longer hold more memory than the request limit allows.

## 0.37.5 (2026-12-25)

### Features

- plan and deliver work as small sequential pull requests (#3610)
- point plan reads at section lookups and slim note listings (#3608)
- add opt-in ranked search to fs_grep (#3605)
- use Claude Sonnet 5.6 in agent packages and examples (#3716)
- add a file store so harnx-review runs without NATS (#3721)
- Add opt-in ranked search to fs_grep. Set `mode: "ranked"` to find representative matches across code, docs, and tests using literal terms. Regex search remains the default.
- `harnx-review --store files` keeps review state in a local directory and runs without NATS (single user, local mode). The `reviews` tools are not served in this mode yet, so agents can't link reviews or read feedback. Linking, feedback and review of plans held in local files arrive with the MCP mode.
- Add Claude Sonnet 5.6 for the Claude API and US Bedrock. Pantheon and coding agents now use Sonnet 5.6 wherever they used Sonnet 5.5, keeping the same fallback order. Sonnet 5.6 defaults to medium effort.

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
- Running workers now recover when their NATS activation stream or consumer is deleted or recreated. Before, they retried a consumer that no longer existed until they were restarted, so sessions on that cluster stalled. Workers also detect a consumer left past the end of a recreated stream, which received nothing even after a restart, and replace it.
- A worker starts work on a long session faster. The checks it makes before calling the model each read the session's whole log again; they now share one copy, and each later read fetches only the entries written since.
- harnx now raises the replica count of an existing cluster activation stream (`WORK_NOTIFY_<cluster>`) to the configured `replicas`. Before, a stream first created with one replica kept it, so no session on that cluster could be activated while the server holding the stream was down. harnx never lowers the count, and if the NATS server refuses the raise it logs a warning, keeps using the stream, and waits 10 minutes before trying again.
- More AG-UI requests that a retry can fix now answer HTTP 503 instead of an error that looks final. Resuming a run returned 500 when the server never got an answer about the approval decision, and a prompt returned 409 when its session was deleted just before the prompt was admitted. When a request is refused because the server could not read the session, the server log now names the session and the cause.
- Keep credentials out of the MCP bridge's startup log. Proxy and npm registry URLs still appear there, with any username and password replaced by `***`.
- `harnx call bash` runs a script that starts with a Python shebang without needing `--tools`. It finds the tools the script calls as `tools.NAME` instead of failing with a Bash syntax error.
- `harnx call tool` and `harnx call bash` now start the tool servers that middleware helper tools need. Before, a call through middleware such as `aws-creds` failed with "middleware tool ... is not allowlisted" unless something else had already started the helper's server.
- A `timeout_secs` that a client sends to `harnx-serve` no longer extends an agent's shorter `run_limits.timeout_secs` when only the workers have the agent files. The worker now uses the shorter of the two. A client timeout longer than `harnx-serve`'s own global limit is also no longer ignored when the agent's limit is longer still. Update workers before `harnx-serve`: an older worker still lets the client's value replace the agent's limit.
- After a model fallback, context checks use the context window of the model that answered. Before, `harnx_agent_session_compact` could tell an agent to keep working when the fallback model was nearly full, `harnx_agent_session_history_read` could return more than the fallback had room for, and compaction could keep a prompt too large for it.
- A sub-agent `session_wait`, or a `session_send` with `wait`, whose time ran out while it was re-reading the child's log reported `unknown` for a child it had already seen running. It now reports `pending`, as other expired waits do.
- When recording one call's result fails partway through a parallel tool round, the calls that already finished and were recorded keep their results. Before, the transcript reported every call in the round as failed, so the model could redo work that had already been done.
- The first answer to an interaction is no longer reported as already applied when the worker is slow to reply. The command is sent again after half a second, and harnx took the worker's reply to that second send, which had found the first one's answer recorded, for the outcome. An answer that really was recorded earlier is now also reported as already applied when the worker's reply never arrives.
- Searching an earlier tool result with `grep` in the session history tool shows as much of a long matching line as `max_output_bytes` allows. A row could come out narrower than necessary when a slightly wider one reached the start or end of the line and fit.
- A lifecycle hook that fails to run, for example because its script calls a command that doesn't exist, now shows a warning that names the event, the hook and the reason. Before, a hook with the default `on_error: allow` failed with only a line in the worker log. The Web UI now also shows the warnings and errors that a turn reports, such as a prompt rejected by a hook, which it used to drop.
- Answering an interaction no longer reports `after_complete` when your own answer was recorded and its tool round finished before the worker's reply arrived. It now reports the answer as applied.
- `jira-auth-hook.py` now decodes the `go-keyring-base64:` and `go-keyring-encoded:` values that acli stores in the macOS keychain, instead of sending them to Atlassian as the API token.
- Compacting a local session now runs. `.compact session`, the web UI's **Compact session** and `harnx compact session` sent the request where no local worker listens, so it never ran, and after the first two every later prompt was refused with "session busy". A session already stuck that way recovers when you compact it again. `harnx compact session` also no longer submits requests that workers refuse to run, and interrupting it or letting it time out on a local session doesn't block the next prompt.
- Loop detection now counts a call that keeps failing with the same error when each attempt records a different partial result, such as a sub-agent call that starts a new child session and times out every time.
- Tool servers started with `--mcp-http --port 0` now log the address they are listening on. Before, the "serving MCP HTTP at" line showed port 0, so there was no way to tell which port the system had picked.
- Stop two credential leaks in `harnx-mcp-remote`. The `--mcp-stdio` proxy no longer follows HTTP redirects, which could send `--header` values and tool arguments to another host; if your upstream redirects, set `--url` to the final address. Native mode now redacts the credential in use from an upstream's input requests, and withholds a request whose link or form structure contains it.
- `harnx-mcp-remote` in shared NATS mode no longer exits when NATS or the upstream MCP server is unavailable at startup. It retries both with a backoff that starts at 1 second and doubles up to 60 seconds, logging a warning for each failed attempt, and registers its tools once both are reachable. NATS warnings name only the kind of failure; upstream warnings carry the same redacted diagnostic startup failures printed before, with configured credentials removed and no upstream text in client-credentials mode. Before, it exited non-zero, so a Kubernetes pod went into CrashLoopBackOff. Under `harnx worker` the worker's 15-second registration timeout still applies, so there the retry only covers dependencies that come back within it. `/healthz` stays 503 while it retries, and SIGTERM or SIGINT during the retries exits cleanly without registering.
- `harnx-mcp-remote --mcp-stdio` now reconnects after the upstream MCP server restarts, expires the session or closes the connection, instead of failing requests until the proxy is restarted. The request that hits the loss returns an error and is no longer resent automatically, since the upstream may already have run it; the next request opens a new connection and fails if that takes more than 10 seconds. The first connection still has no time limit. Without `--oauth-token-url`, the error and log line for a failed connection attempt no longer include the username, password and query string of `--url`, and redact those and the `--bearer-token` and `--header` values if the upstream quotes them back. Quoted usernames and query values under 4 bytes are not redacted, and a `--header` without a colon is still shown in its configuration error. Tool calls that fail because the proxy can't connect count as errors in `harnx_tool_calls_total`.
- Report a misspelled or missing agent as `agent '<name>' not found`. The error used to say `Unknown built-in agent`, but harnx has no built-in agents.
- Traces no longer show a token count as zero when an OpenAI-compatible or Gemini provider didn't report it. A request missing its input or output count now gets cost status `partial` instead of `priced`, and one with no usage at all gets `no_usage`.
- harnx can log in to a NATS broker with a user and password: set `user` and `password` in `nats_servers/<cluster>.yaml`, or `HARNX_NATS_USER` and `HARNX_NATS_PASSWORD` for workers and tool servers. Credentials written in the URL (`nats://user:password@host` or `nats://token@host`) are now sent too. They were ignored before, so a broker that lets unauthenticated clients in accepted harnx as its default user. If a URL of yours holds credentials that were never used, check them before you upgrade. Harnx no longer prints a broker URL's credentials when a connection fails.
- When a tool result is too large for the session log, the original saved for `attachment_read` no longer includes user-only data such as interactive surfaces, so the model can't read them there. The session still keeps the surfaces, and frontends show them as before.
- In the web UI, an attachment waiting to be sent shows a paperclip icon next to its file name. The file extension used to be drawn there and ran over the name.
- Make long plans cheaper to work with. `plans_list_notes` now returns each note's summary, capped at 200 characters, with a null `body`; only notes without a summary get a body preview. The plan, task and note getters now say how to read one section or search with `attachment_read`, and Atlas reads the whole plan once, then looks up the parts it needs.
- With trace export off, the default `info` log of `harnx-serve`, the worker and the tool servers no longer has a line for every tracing span and span field (`tool_call`, `llm_request`, `agent_activation` and so on). Failed model requests and failed tool calls now get their own log lines. Set `HARNX_LOG_LEVEL=debug` to see the span lines again.
- A jq filter that doesn't compile now reports what the parser expected, what it found, and the line and column, with a short excerpt, instead of a debug dump that printed the whole filter twice. This covers package patches, agent `patches`, client request patches and the session history `jaq` option. A failed tool server patch also names the package and its patch file.
- Fixed a panic when prompting a session whose agent name or session ID contains characters harnx can't use, such as a `.`, or whose session ID is shorter than 6 characters. The prompt now fails with an error that names the allowed characters or the minimum length, and a new session with such a name or ID is refused before anything is stored.
- Starting a session on the local broker reports why it failed. An error that retrying can't fix, such as a refused write or a bucket that can't be created, is shown at once instead of after 15 seconds as a bare "Timed out reserving a new NATS session ID". When the reservation does time out, the message includes the last failure.
- In plan reviews, tapping an attachment's name, its "opens in new tab" label or its image preview now opens the attachment in a new tab. Before, nothing on the attachment's card was a link.
- `harnx-review` keeps serving a comparison it already has when corrupt cache directories leave no room to refresh it. Before, the request failed with HTTP 413 as soon as the refresh was due. A cleanup that finishes while another repository is being admitted also no longer produces a false "unbound repositories require operator removal" error. The cached clone's own `committer.name` and `committer.email` settings can no longer push its reflogs past the size the cache reserved.
- In the diff review UI, a new "Wrap lines" button shows long lines whole instead of making you scroll sideways. With wrapping off, the horizontal scroll bar is larger and stays at the bottom of the window while any part of the file's diff is on screen, so you no longer have to go to the end of the file to reach it.
- `harnx-review` infers the head branch for reviews linked by commit id when exactly one eligible remote branch points at the reviewed commit. A pull request link additionally requires a base branch label. With an inferred head, the review page shows its name in the header, and "Open PR" (or the existing pull request) appears as it does for reviews linked by branch name.
- Fix signing out of the diff-review UI after another tab replaced the session's security token. Sign-out now fetches the current token and retries once, instead of failing repeatedly and leaving the session active.
- `harnx-review` now shows the pull request link next to the submit button once your approval (with 0 selected comments) is saved. It shows a secondary link to an existing PR (`PR #<n> (<state>)`), a primary "Open pull request" link when no PR exists and the remote branch still matches the pinned commit, or a "Branch moved past pin" badge if the branch has moved. When a PR link or badge is shown beside it, the "Already ready (0)" button uses the secondary style while staying clickable. Nothing is shown for plan or worktree reviews, when the PR lookup fails, or when the comparison has no branch labels.
- The diff-review UI no longer discards unsaved drafts when GitHub rejects the review server's own credential twice in a row. The server now reports this as `401 authentication_required` instead of `403 repository_access_denied`, so the UI asks you to sign in again and keeps your drafts. Drafts are still cleared when you really lose access to the repository.
- An open review page in `harnx-review` no longer skips its 15-second reconciliation when that falls due at the same moment as the access recheck. Before, the recheck cancelled the reconciliation, so a change whose live notification was lost could take another 15 seconds to show up.
- `harnx-review` now refuses a session link record that is too large with a storage limit error, before sending it to NATS.
- In the diff review UI, a file's header (its name, collapse button and Viewed checkbox) now stays at the top of the page while you scroll through that file. Collapsing a file partway through, or marking it viewed, keeps you at that file, and Comment on file brings the comment editor into view.
- A script that calls a tool needing a person now says what is missing. The command exits 126 with `needs approval: <tool>` or `needs user input: <tool>`, and Python raises a `RuntimeError` with the same reason. The message tells the model to call the tool directly, unless only scripts may use that tool. Before, both cases read as `blocked` or as a plain tool error.
- A script that reaches its time limit is now always reported as timed out. Before, if a tool panicked while the timeout was stopping it, the script could be reported as failed, with no mention of the time limit.
- `session/get` returns the same row IDs each time it reads an unchanged session. Tool rounds, tool results, runtime notes and other rows with no stored ID used to get a new random ID on every read, so a client couldn't look up a row it had saved earlier. `session/history` now also keeps the IDs of cancel and sub-agent notes.
- Structural reads recover after an outline runs out of time. Indexing a large document stops after about 2 seconds, which a busy machine can exceed, and the partial result was cached. Every later outline or `select` of the same content then failed in that process, even once the machine was idle. The next read now indexes the document again.
- The Web UI's sub-agent status cards are readable on narrow screens. The spinner, status and buttons now sit below the agent name, session ID and metrics, instead of squeezing the session ID into a column one character wide.
- On Linux, editing a message or config file without an editor configured now opens the system's `sensible-editor` or `editor` command before trying `nano`. An editor that can't be found is now named in the error, and an empty `VISUAL` or `EDITOR` counts as unset.
- Tool call rows for `bash_exec`, `bash_read_exec_log` and `fs_read` no longer show empty labels such as `[head:]` for omitted options. Commands that start with a shebang, such as Python scripts, now show that line and no longer have a `$` shell prompt.
- Show the selectable agent before the session title in TUI resume suggestions. Both pickers now show repository and branch details on a separate line so long titles can't hide them.
- Keep sub-agents linked correctly when the TUI rebuilds a transcript, for example after opening a session or compacting it. A failed or interrupted sub-agent call keeps the row that opens its child session. When two prompts run on one child at once, the child's view stays on the newer prompt instead of moving to the older one.
- The TUI now starts with ordinary keyboard input when the terminal doesn't answer the keyboard-enhancement query, instead of exiting. If terminal setup fails partway, harnx restores the terminal before it reports the error.
- A worker that gives up on a session whose metadata record can't be read now hands the activation back at once. It used to retry reading the same record for 45 seconds on every attempt, holding the session's lease meanwhile.
- A turn whose worker claimed the session and then stopped within the first couple of seconds now fails after about 15 seconds with "The worker handling this session stopped without answering". Before, the client waited the full claim timeout (60 seconds by default) and then reported that no worker had claimed the session.
- On Windows, the local `nats-server`, workers and tool servers that harnx starts now stop when harnx exits, including after a crash or a forced stop. Before, a `harnx-serve` that had started the local `nats-server` left it running.
- A starting worker now creates the cluster activation stream (`WORK_NOTIFY_<cluster>`) with the configured `replicas`, or raises an existing stream to that count. Before, it always asked for one replica, so the stream had no failover until something published an activation.

#### Links in the TUI's URL confirmation dialog keep their full target when only part of the link is redrawn. URLs with non-ASCII characters now link to their encoded ASCII form, which OSC 8 requires; the dialog still shows the URL as given. A URL over 2,083 bytes, as given or once encoded, is no longer a link. Neither is one that contains invisible characters or spaces, or one that isn't completely on screen, because it could open a different address than the dialog appears to show. The URL also stays plain text if any part of it can't be drawn inside the dialog's width.

The URL dialog now grows up to the height of the screen to show the whole URL, also over an open read view. If the content still doesn't fit, scroll it with PgUp/PgDn or the mouse wheel; the URL becomes a link once all of it is in view. In this dialog and in the other interaction and surface action dialogs, PgUp/PgDn no longer skip rows when the dialog is short, the mouse wheel scrolls the dialog under it, and the border shows when there is more above or below.

## 0.37.4 (2026-12-22)

### Features

- fix weekly refresh and adopt Opus 5.6 and Gemini Helium (#3599)
- Add an optional GitHub webhook receiver to `harnx-github-pr-tools` (`--webhook-addr` / `HARNX_GITHUB_PR_WEBHOOK_ADDR`) so watched pull requests poll soon after GitHub reports activity (best-effort, typically within about a minute and a quarter) instead of waiting for the next regular poll (every 15 minutes for active watches, hourly once idle).
- Add Claude Opus 5.6 for Claude and US Bedrock and Gemini Helium for Gemini and Vertex AI. Pantheon moves from Opus 5.5 to 5.6. Check [Anthropic’s retention requirements](https://platform.claude.com/docs/en/models/opus-5-6/migration-guide#data-retention) before upgrading. Pantheon and the coding assistant use Helium wherever they used Hydrogen. For the Gemini API, replace deprecated `gemini-4-argon` with `gemini-4-carbon` in custom configurations.
- `harnx-serve` now supports an optional separate origin for risky `/v1/cid` attachment previews (`--attachment-base` / `HARNX_SERVE_ATTACHMENT_BASE` / `serve_attachment_base`). When configured alongside `--public-url` (`HARNX_SERVE_PUBLIC_URL` / `serve_public_url`) and a shared signing secret (`HARNX_SERVE_ATTACHMENT_SECRET` or `HARNX_SERVE_ATTACHMENT_SECRET_FILE` / `--attachment-secret-file`), `harnx-serve` binds a second listener on `--attachment-addr` (`HARNX_SERVE_ATTACHMENT_ADDR` / `serve_attachment_addr`, default `127.0.0.1:8001`), prints `Attachments:` at startup, and redirects authorized `?preview` / `?preview=2` requests for non-allowlisted types (`text/html`, SVG, PDF, `application/octet-stream`, and unknown types) via `303 See Other` to 10-minute HMAC-signed URLs on the attachment origin instead of executing HTML on the primary origin. The attachment listener serves original bytes inline without a CSP sandbox (keeping `frame-ancestors 'none'`, `X-Frame-Options: DENY`, `Referrer-Policy: no-referrer`, `X-Content-Type-Options: nosniff`, `Cache-Control: private, no-store`, and no CORS), checks the request host, redacts signed paths from server logs, and bounces validly signed expired links back to `<serve_public_url>/v1/cid/<encoded-cid>?preview=2` so reloading open tabs keeps working. Behavior is unchanged when `serve_attachment_base` is unset.

### Fixes

- distinguish disputed impact and missing coverage in reviews (#3597)
- count only changed files in commit comparisons (#3600)
- push back on review-driven scope and redundant tests (#3602)
- Sending a prompt to a long session is faster. Before appending a prompt, serve checked every earlier prompt's admission one read at a time, two reads per prompt; it now reads one record per earlier prompt, many at once.
- `harnx-review` can now open small commit comparisons in repositories with more than 20,000 files. The 2,000 changed-file limit still applies, and local `WORKTREE` scans keep their existing limits.
- Session logs load in batches: workers, the CLI and the TUI read long logs with a few requests instead of one per entry. When the cluster is slow to create or answer a load's consumer, the load gives up on it after 2 seconds and reads one entry at a time; a broker that refuses consumers outright, such as one at its consumer limit, is logged as a warning at most once a minute.
- The TUI Markdown renderer now treats bare `http://` and `https://` URLs as links. They're styled like other links and listed as selectable links after the Markdown block, so arrow keys and Enter can open them. Wrapping no longer splits a URL at `/`, `?` or `-` when it fits on a row, and a URL wider than the screen continues from column 0 instead of picking up list indentation, so copying it or letting the terminal detect it no longer inserts spaces. Trailing sentence punctuation and unbalanced closing parentheses aren't part of the URL.

## 0.37.3 (2026-12-21)

### Features

- Breaking change: hosted (`--auth-config`) harnx-review now connects to NATS through the `HARNX_NATS_*` environment variables, like local mode and every other harnx NATS client. The `nats_url`, `nats_credentials_file`, `nats_tls`, `nats_tls_ca`, `nats_tls_cert`, `nats_tls_key`, `nats_replicas` and `nats_ignore_discovered_servers` auth config keys are gone, and startup fails with a message naming the move if any of them remain. NATS `.creds` file authentication is no longer supported; use `HARNX_NATS_TOKEN` or TLS client certificates. Connection failures print a fixed message without the URL, token or underlying error.
- `harnx-review` now serves plan reviews in OAuth mode too. `reviews_link_plan` returns a link carrying a per-generation capability token (`?token=`); every `/api/plans/...` call must send it as `X-Review-Token` on top of the mode's normal sign-in and CSRF checks, and a missing or wrong token answers the same 404 as an unlinked plan. Plan reviews opened before this release have no token until `reviews_link_plan` runs again for the plan, which keeps the review's generation and comments; re-run it for plans still under review and share the new link. Plan attachments move off the review origin onto a second listener: local mode binds a random second port on the review address, OAuth mode binds `--attachment-addr` (default `127.0.0.1:8087`) for `--attachment-base`, a host other than the public base's, and serves no attachments without it; its `healthz` sits under the attachment base path. A failed attachment byte read answers 503 `attachment_unavailable`. HTML attachments now run their scripts in a sandboxed opaque origin instead of with the reviewer's authority on the review origin. `GET /api/plans/{plan}/attachment` is removed; plan responses carry each attachment's `href` instead, and agent feedback carries the bare page URL without the token. Trace content capture now records `reviews_link_plan` (and its raw NATS alias `link_plan`) arguments and results as `"[excluded]"`, since the link opens the review; session transcripts still hold the link, so treat them as sensitive. The startup plan-store warning now includes the NATS error, and listener failures name the listener that failed.
- Breaking change: harnx-review now picks its mode from `--auth-config`: with an auth config it runs the OAuth service, and without one it runs local mode on a random loopback port. `--local-mode` (`HARNX_REVIEW_LOCAL_MODE`) and `--harnx-tools` (`HARNX_REVIEW_HARNX_TOOLS`) are removed; drop them from command lines and environments. `--addr` (`HARNX_REVIEW_ADDR`) now requires `--auth-config` and fails at argument parsing without it, while OAuth mode still defaults to `127.0.0.1:8086`. OAuth mode always serves the `reviews` toolset and feedback delivery, so its NATS account needs the tool registry and registrations permissions described in the deployment runbook. A non-OAuth service that denied every content route is no longer available.
- `harnx-review` local and OAuth modes now share one startup path, router and outer request bounds: local API routes enforce the request limit, URL limit and deadline (a timed-out request now answers `504 request_timeout` instead of 503), and `--public-base` defaults to the bound address on a loopback `--addr`. OAuth sign-in and session routes now sit under the same outer bounds, so when the request limit is full or the deadline passes they answer `503 busy` or `504 request_timeout`. Any `127.0.0.0/8` address now counts as a loopback public base, a local write with more than one `x-csrf-token` header is refused, and a panicking listener or tool server now stops the whole process instead of leaving the rest running.
- Breaking change: harnx-review no longer serves the machine HTTP API. Agents read and answer review feedback through the `reviews` tools (`reviews_feedback`, `reviews_reply`, `reviews_resolve`). A hosted auth config that still has a `machines` key fails at startup with "the machine API was removed; remove machines from the auth config"; drop the key and the bearer keys it hashed.
- Breaking change: harnx-review now uses one cache root in both modes, `--cache-root` or else `<user cache dir>/harnx-review`, and no longer takes an exclusive startup lock on it. Hosted deployments that relied on the old `.harnx-review-cache` default in the working directory start with an empty cache at the new location, which costs one cold re-clone per repository; set `--cache-root` to keep a specific path, and in Kubernetes point it at a volume inside the pod. `--local-cache-base` (`HARNX_REVIEW_LOCAL_CACHE_BASE`) is removed: use `--cache-root` (`HARNX_REVIEW_CACHE_ROOT`). When the OS reports no user cache dir, the Unix fallback `<temp dir>/harnx-review-<uid>` is now created `0700` and refused unless it's a real directory owned by the current user and not group- or world-writable.
- Render classified runtime notes as closed native `<details>` disclosures with compact labels in the Web main transcript and archived history modal, replacing raw inline `[Runtime note]` user bubbles while preserving full literal text on expand. Clients opt in via `x-harnx-snapshot-features: runtime-notes` to receive atomic snapshot units (`history_snapshot_start` followed by `MESSAGES_SNAPSHOT`, `session_compaction`, enabled reasoning/coalescing companions, and `history_runtime_notes`), and `session/get`, `session/history`, and `GET .../history` responses include matching `history_runtime_notes` maps.

### Fixes

- Web UI transcripts appear faster: serve reuses its NATS connection to a configured cluster and skips repeated work when a session is opened.
- `harnx-review` now refuses a `--public-base` or `--attachment-base` whose path contains `:` (for example `https://reviews.example/:x/`) with a configuration error at startup, instead of panicking while it builds routes. The deployment guide (`docs/deployment/review.md`) now covers running harnx-review as a tool server on the shared harnx NATS account: the NATS permissions it needs (checked by a test against `crates/harnx-review/tests/it/data/nats-permissions.conf`), worker scope setup, a Kubernetes example, nginx access-log settings that keep review tokens and attachment credentials out of logs, and upgrade notes.

## 0.37.2 (2026-12-19)

### Features

- watch branches before pull requests open (#3532)
- run offline agent tests from package checkouts (#3541)
- add the Coeus product discovery agents (#3540)
- interview and review feature specs with Techne (#3551)
- let Techne hand feature specs to Daedalus (#3563)
- Consecutive calls to the same polling tool on the same target now fold into one row in the TUI and Web UI: three `session_wait` calls on one sub-agent prompt show a single row for the latest call with a `×3` count. A tool opts in with `ToolSpec::with_coalesce(CoalesceRule::new([...]))` (or `_meta["harnx:coalesce"] = {"key_args": [...], "group": "..."}` for a third-party MCP tool), naming the arguments that identify "the same" call. The runtime computes an opaque `coalesce_key` per call and the clients fold runs of consecutive calls that share it; assistant text, user messages and runtime notes between calls split a run, reasoning doesn't. `harnx-serve` exposes the key additively for external clients, and `crates/harnx-serve/docs/clients.md` documents the grouping rule. Sub-agent `session_wait` and `session_load`, and the bash `wait`, `status` and `read_exec_log` tools, declare rules. Sessions recorded before this change have no keys and don't fold.
- Pantheon agents can now read pull requests through the `github_pr` tool server instead of the `gh` CLI. Aristarchus, Atlas, Sisyphus and Pytheas get the eight read tools (pull request details, files, diffs, comments, reviews, checks and stored artifacts). Atlas also gets `comment_on_pull_request` and `update_pull_request` and answers PR feedback with them when they're registered. When it has the write tools (the local Pantheon spec grants it only the read tools) and is asked to post its review on a pull request, Aristarchus publishes it as an "Aristarchus review" artifact tied to the reviewed head commit plus a short linking comment, falling back to a bounded summary comment only when the artifact write is definitely rejected; it still stores the review-result note and replies to its caller either way. Prompts fall back to the `gh` CLI where the tools aren't registered. See docs/github-pr-tools.md.
- `github_pr_watch_pull_request` can watch a branch before its pull request exists. Pass `repo` and `branch`, plus `head_owner` for a branch in a fork and `base` to pick the branch it merges into. With no open pull request the watch reports `waiting_for_pr` and sends the session a message once one is opened, with everything already on it. The watch stops on its own when the pull request is merged or closed, or when the branch has several open pull requests, and the message says so. `github_pr_unwatch_pull_request` takes the same branch arguments and no longer needs the pull request to be open, and `github_pr_list_pull_request_watches` shows each watch's status and branch. Atlas and Sisyphus now register the watch from Clio's branch right after pushing and no longer unwatch merged or closed pull requests.
- GitHub API access and credentials now live in a shared `harnx-github` crate, so other tool servers can reuse `harnx-review`'s PAT and GitHub App handling, including per-repository installation lookup and token caching. The client can point at another API base such as Prow's ghproxy, make conditional requests that return `304 Not Modified` with the response's ETag, refuse redirects, raise or lower the response size cap per request, and pass every request through a rate-limit policy hook. `harnx-review` behaves as before.
- `harnx-review` no longer requires `--github-installation-id` with a GitHub App backend. Without it, the service looks up each repository's App installation, caches the repository's binding for 30 minutes, and keeps one installation token per installation, so one deployment can review repositories across several accounts the App is installed on. An explicit installation id keeps the previous single-installation behavior with no lookups. Automatic mode trusts every account that installs the App, so keep the App private or pin the installation id.
- Add `harnx-review --local-mode` for running the review UI as a single-user loopback service, such as a harnx tool server. It connects to NATS from the `HARNX_NATS_*` environment, acts as the owner of the PAT in `HARNX_REVIEW_GITHUB_TOKEN_FILE` without OAuth or an auth config, derives its public base from the bound port and rewrites review URLs to it, and gives each process a private cache directory (under the user cache dir or `--local-cache-base`) while cleaning up those of exited instances; a group-writable base is accepted only if it's sticky or the group is the user's private group, and anything other-writable and not sticky is refused with a hint to pass `--cache-root`. `--cache-root` refuses those generated instance directories, which another instance's cleanup could remove. Writes require the exact loopback `Host` and `Origin` plus a CSRF token, and API reads a browser marks as cross-site are refused. The token is read once, so replacing it needs a restart. The web app retries its session check while the server is still resolving the token owner and hides sign-in controls when no login exists; if the token can't be used it shows the error with a retry button. Hosted mode is otherwise unchanged, except that review and comment URLs in browser review responses and `/api/compare` are now rewritten to its public base too (the machine API is unchanged), so links saved by a local instance or under another path prefix point at the deployment serving them.
- Add a per-server `linger` setting to worker-managed tool servers. In a `tool_servers/*.yaml` file, `linger: <seconds>` overrides the worker-wide 60-second idle window for that server, and `linger: never` prevents idle shutdown until the worker shuts down. A crashed `never` server stays down until the worker restarts. Leaving `linger` unset keeps today's behavior. Edits to `linger` take effect after a worker restart. A server whose first start was abandoned, for example by a timed-out tool reservation, is now started by the next request instead of staying unavailable.

#### New `harnx-github-pr-tools` tool server lets an agent watch a GitHub pull request with `watch_pull_request`, `unwatch_pull_request` and `list_pull_request_watches`. It polls GitHub with conditional requests and sends the watching session one message per poll with new comments, submitted reviews, failed checks, a merge conflict, or the merge or close, waking the session if it's idle. Watches are stored in a new `harnx_pr_watches` NATS KV bucket (the `pr_watches` module in `harnx-blob-store`), expire 3 days after they were last registered, and one replica polls at a time under a lease. It uses a GitHub App, `GH_TOKEN`, `GITHUB_TOKEN` or `gh auth token`, and `HARNX_GITHUB_API_URL` can point it at a caching proxy such as ghproxy. The binary ships in release archives and the Docker image. See docs/github-pr-tools.md.

Pantheon adds a `github_pr` tool server (`linger: never`), gives Sisyphus and Atlas the watch tools, and tells them to watch a pull request after opening or updating it; locally they still wait for it to stabilize first.

#### harnx-review can serve a `reviews` harnx toolset over NATS with `reviews_link`, `reviews_reply` and `reviews_resolve`. Local mode always serves it; hosted replicas opt in with `--harnx-tools` and set `--session-cluster` for routing. `reviews_link` records the calling session in the new `harnx_review_registrations` bucket, and a Submit that changes a reviewer's ready selection then prompts every linked session with the submitted feedback, the same way any harnx client sends a prompt. A link is tied to the session's creation time, so a session deleted and recreated under the same id doesn't inherit it. In hosted mode the tools act with the service's GitHub reach; see the deployment runbook for the NATS permissions they need. `NatsSession::new_with_resolved_replicas` is now public so harnx-review can do that. Pantheon adds a `reviews` tool server (`linger: never`), gives Atlas and Sisyphus the tools, and their prompts describe the `reviews_*` review workflow when the worker has those tools registered, and the bash `review_*` workflow otherwise.

Release archives for harnx-review now build in their own release job on every platform: linking the harnx runtime for these tools roughly tripled its link memory, and next to harnx-worker it would have pushed the shared job past the runners' 16 GB.

#### `harnx-review` no longer holds a request open while it clones a repository or fetches a missing commit. The clone or fetch runs as a background job; the request waits up to 3 seconds and, if the job hasn't finished, answers HTTP 503 `{"error":"preparing","message":"cloning repository; retry shortly","retry_after_seconds":2}` with `Retry-After: 2`. Retrying succeeds once the job lands, and closing the page or dropping the request doesn't cancel it. Branch freshness refreshes no longer delay a response: it serves the tip already cached while the refresh runs. `reviews_link` starts the clone in the background so the page usually finds it under way. Each process runs at most 4 clone/fetch jobs at a time. A clone that fails for a repository reason, such as exceeding the size limit, is recorded under `.failures/` in the cache root, and every process sharing the root returns that error for 3 minutes without retrying the clone. Job failures are logged to stderr.

The pantheon machine review client's `url` operation retries `preparing` for up to 240 seconds, honouring `retry_after_seconds`, and then returns `{"error":"review_preparing",...,"retry_after_seconds":n}`. `comments`, `reply` and `resolve` don't retry and return the same `review_preparing` result.

#### `harnx-review` local-mode processes now share one cache root, `~/.cache/harnx-review` (or `<--local-cache-base>/harnx-review`), instead of each process cloning into its own `instances/i-<random>` directory. A repository is cloned once per host and reused by later processes and after restarts, and warm fetches update the clone in place while other processes keep reading it, so `reviews_link` on a large repository no longer pays for a fresh clone in every new process. Processes coordinate with `flock` locks under `.locks/` in the root, which assumes one user and a local filesystem; with a home directory on NFS, point `--local-cache-base` at a host-local directory. Git commands that write the cache run under a supervisor (the `harnx-review` binary itself) that keeps the repository locked until a killed process's git is reaped, at most the 30-minute fetch timeout plus a 2-second grace on Linux. Clone and fetch commands get that 30-minute deadline; other git commands keep 120 seconds. The default `--cache-idle-seconds` is now 14 days (was 7). A hosted replica still owns its root exclusively and can't share a root with local processes.

The old `instances/` tree is ignored, not migrated or deleted. After upgrading, stop any old `harnx-review` local processes and run `rm -rf ~/.cache/harnx-review/instances` (or the same path under your `--local-cache-base`) to reclaim the space, and don't point `--cache-root` into it.

Quota checks include completed refs and cache metadata before a clone or warm update reports success. Reader-held capacity returns retryable `preparing` without failure backoff; an oversized historical pin no longer backs off rebuilding current heads. Windows cleanup handles read-only Git packs, and Git commands wait for their entire Job Object to stop before releasing cache write locks.

#### `harnx-review --local-mode` can now review a harnx plan.

The new `reviews_link_plan {plan_url}` tool takes a `cid:plan:<agent>/<session>/<slug>` index URL and returns `{plan_url, url, generation}`; the URL opens a page listing the plan index, tasks, notes and the `cid:media:` attachments they link. Reviewers comment on line ranges or whole items of the stored Markdown, and on whole attachments. HTML attachments preview in a sandboxed iframe without scripts and raster images show inline, both up to 8 MiB; other types show metadata only. A comment records the item revision it was made on, and the page flags it when the item has changed since. Submit prompts every session that linked the plan for the current generation, as commit reviews do. `reviews_reply` and `reviews_resolve` take either `repo_id` with `head_sha` or `plan_url`, and reject calls that name both or neither. Plan review is local mode only: hosted mode answers `reviews_link_plan` with an error and serves no plan routes. The review process needs read access to the `harnx_plans` KV bucket and the `harnx_attachments` object store, and never creates them. Review documents now store `repository` as optional and comment anchors can carry a `plan` anchor, so an older `harnx-review` binary can't read plan review records written by this one; local mode runs one process per worker, so this only matters when binaries of different versions share a NATS account.

Pantheon gives Daedalus `reviews_link_plan`, `reviews_reply` and `reviews_resolve`. When `reviews_link_plan` is available, its prompt tells it to offer the review URL after storing a plan, then update the plan and reply to and resolve each submitted comment with `plan_url`. The shared review feedback prompt for Atlas and Sisyphus notes that reply and resolve accept `plan_url`.

### Fixes

- wrap and copy transcript code blocks (#3513)
- withhold stalled comment cursor; name redirects (#3521)
- reuse committed prompts during attach recovery (#3520)
- ground Coeus and Daedalus plans in interviews (#3546)
- start Coeus interviews with problem discovery (#3549)
- Fix a TUI bug where recovering a session after the agent replied could append the original prompt again, making it appear twice in the transcript and in later model context.
- `harnx prompt` (non-TUI) now updates long-running progress in place when stderr is an interactive terminal. Repeated `[sub-agent] running ... elapsed=…` heartbeats for one sub-agent, and repeated `⋯ <tool> still running (…)` notices for one tool call, overwrite the previous line instead of adding a new one each time, as long as nothing else was printed in between. Lines asking for input (`[sub-agent] awaiting ...`) and final `done`, `failed` or `cancelled` lines are never overwritten. Pipes, log files, `TERM=dumb` and Windows still get one line per update, unchanged.
- For sessions using the cohort log layout, the server now also treats an entry missing from the middle of a session's history as a lost session identity: it retires the session's actor, and the next request attaches a fresh one. Before reporting any such loss, including a history page that ends early, it rechecks the session's record, so a changed or deleted record is reported instead.
- Fix a TUI bug where submitting a message while idle with a remote agent selected opened the agent picker instead of sending the message.
- Load session transcripts in the Web UI much faster on remote NATS clusters: harnx-serve now reads a session's log with one bulk read per pass instead of one request per entry, and no longer rechecks session metadata around every entry.
- `list_pull_request_comments` no longer returns a `next_since` when one comment source is stuck at its page cap behind older comments edited since `since`, even if the list was also cut to fit: any later cursor could skip that source's unread comments. A write that GitHub answers with a redirect now names the `Location` it pointed to and says the repository may have been renamed or transferred.
- `reviews_link` no longer clones or diffs the repository before answering. It resolves the head and base and their merge base through the GitHub API and returns the same pinned review URL, so linking a large repository no longer runs into the tool's 60-second timeout. `head` and `base` now resolve as branch names or full commit ids only: a name that's only a tag returns `ref_unavailable`. If GitHub doesn't answer within 40 seconds, the call fails with `github_timeout` and no review or link is recorded. Comparing commits with unrelated histories through GitHub now reports `invalid_request: commits have no merge base`, as the local path does, instead of looking like a missing repository.
- `harnx-review` starts under `umask 0002` and no longer checks or enforces permissions on cache paths (#3526). It used to refuse a cache root that wasn't `0700` and owned by the service user, and ancestors that were group- or other-writable unless sticky, below a private directory, or the user's `~/.cache` with a user-private group. Containers, shared primary groups and sandboxes without NSS lookups failed to start. Now an existing root or ancestor is used as it is, whatever its mode, owner or group, and a cache root or ancestor that is a symlink is followed. A root the service creates itself still starts as `0700`, the lock file still can't be a symlink or a non-regular file, and the root must be a directory. Keeping the cache away from other users is now the operator's job: on a multi-user host put `--cache-root` or `--local-cache-base` under a directory only the service user can access. See "Cache filesystem permissions" in `docs/deployment/review.md`.
- Run declarative package agent tests with `harnx validate --package DIR --tools skip`. Cases can supply variables and tool inventories to check a loaded agent's role, compactor, model order, selected tools, and rendered prompt without starting a broker or tool server.
- Read complete submitted plan and diff feedback through shared, revision-pinned pagination on native reviews_feedback and HTTP routes. Oversized submissions provide exact retrieval arguments instead of agent browser fallbacks; draft feedback stays private and stale continuations fail explicitly.
- The plans and attachments tool servers no longer open a NATS connection on every tool call. Served over NATS, they reuse the connection they serve on; with `--mcp-stdio` or `--mcp-http`, they connect on the first call and keep that connection, so rotated NATS TLS files or tokens take effect there only after a restart. The plans tool server also checks its bucket once instead of on every call, and keeps checking until the bucket's replica count and message TTL setting are reconciled. Each call used to connect again, which reloaded the system root certificates; on macOS that reads the keychain and made every plans call slow. A failed connect is retried on the next call, and calls that were waiting on that connect get its error instead of each retrying in turn. `attachment_create` now creates the attachments bucket with the configured replica count instead of always one. When it can't create or open that bucket, the error now includes why the create failed.
- Reject warm review-cache ref and binding growth before publishing it, including metadata-only pins, while keeping ready readers concurrent. Report terminal cache-capacity errors when corrupt or unbound directories require operator removal, without delaying recovery through clone-failure backoff. Add direct busy-handoff and Windows reparse-policy regressions.
- Keep explicit source=github compatible with omitted source on machine feedback reads, including revision-pinned pagination, while rejecting local and worktree selectors.
- Preserve legacy machine feedback JSON through the existing 64 KiB limit. HTTP callers can request bounded 32 KiB pages explicitly with generation, revision and thread filters. Native and local plan readers keep automatic pagination.
- Cut the GitHub and git work the review service does per file. Each file, snapshot, review open and machine url request now runs the backend GitHub authorization once instead of twice, and replicas remember verified managed comparisons so later file requests skip the merge-base and file-listing commands. A warm file request on a large pull request drops from 9 GitHub requests and 13 git commands to 6 and 8. Access is still checked on every request, and configured-local sources never use the cache. The viewed-state GET response also includes the review version it was read against, so the review page can skip a separate review request.
- Load review diff file contents lazily in `review-web` through a bounded scheduler (max 4 concurrent `/api/file` requests, viewport + 400px `IntersectionObserver` prefetching, priority queue for expand/retry, and drop-on-exit before dispatch), and reuse the embedded `review` payload on `GET .../viewed` to skip redundant reconcile review fetches. While the initial viewed-state read is still pending, each card offers a "Load diff" button; a file 429 keeps already-queued retries and runs them when the cooldown ends; and a transient failure of the old generation's viewed read no longer hides a successor review generation during reconcile.
- Fix plan-review comment retry recovery, selection preservation, and stale submit-conflict notices in `harnx-review`'s browser UI (`review-web`). Retrying an uncertain plan comment create or same-key rebase now preserves every uncertain payload candidate in newest-first order across `409` conflicts and `422` key-reuse responses, stepping back through earlier candidates until the saved comment is acknowledged without duplicating comments or looping (with a `Check rev N save` action for out-of-range line drafts), preserves explicit submit-selection toggles while auto-selecting newly revealed delayed creates, and replaces stale Submit conflict confirmations with a visible error notice when a newer revision or generation supersedes them.
- Add waiting and retry handling in `review-web` for `503 preparing` responses while the server clones or fetches a repository. Comparison loads and snapshot reopens (including `POST /api/reviews/open`) show a cloning status message and retry with capped backoff honoring `retry_after_seconds` up to 35 minutes, cancelling cleanly on navigation or non-`preparing` errors. File diff fetches retry `preparing` across repeated quick responses without holding a concurrency slot during backoff while preserving the 60-second per-attempt timeout, and comment creation displays a retryable message without auto-replaying.
- Wait for Windows Git helper process handles during JobObject shutdown, including after the Git leader has exited, before returning from a timeout or output failure.
- Session route capture and prompt delivery moved out of harnx-review into a new `harnx-session-delivery` crate, so other tool servers can prompt a session after its tool call returns. `capture_route` reads a session's worker lease, `SessionDelivery::deliver_text` appends a prompt under an admission id and wakes the worker (steering a running turn); delivering the same admission id again replays the existing prompt and wakes the worker again. harnx-review's behavior is unchanged.
- Fix the TUI holding back a follow-up that carries attachments, such as a large paste saved as `paste-1.txt`, while the agent is busy. The message is now added to the running session right away, like plain text, so a wait that stops on new messages ends and the agent sees the attachment content.

#### Reject model tool calls outside the completion's declared tool set before tool middleware or providers run, preventing undeclared tools and aliases from bypassing `use_tools`. Script helpers, operator permissions, and replay of already-accepted calls remain independent.

Reject captured local Bash helpers displaced by newly discovered tool aliases instead of dispatching the alias. Keep synthetic Bash reserved even when every helper is displaced.

#### Open attached HTML files directly as-is across TUI, web UI, and Plan Review so interactive HTML mockups and their own scripts run without generated wrappers, sandbox attributes, or injected CSP restrictions.

- **TUI (`harnx-tui`):** Pass original HTML attachment bytes directly to a temporary `.html` file and open it with the system default application for `.html` files (which may be an editor rather than a browser, depending on OS file associations) instead of wrapping HTML in a sandboxed `srcdoc` iframe, while keeping plan selection, navigation history, and non-HTML text viewing unchanged.
- **Web (`harnx-serve`, `web`):** Serve `?preview` and `?preview=2` HTML previews inline as original bytes without injected CSP, and emit `?preview=2` from web attachment links so cached legacy sandboxed responses do not mask the change while preserving authorization, bare download URLs, and non-HTML headers.
- **Plan Review (`harnx-review`, `review-web`):** Remove embedded HTML iframes from Plan Review and turn existing sidebar attachment items and rendered Markdown CID links for eligible `text/html` attachments into native new-tab (`target="_blank" rel="noopener noreferrer"`) links to `/api/plans/{plan}/attachment`, serving original bytes inline with no CSP and `X-Frame-Options: DENY` while preserving ineligible fallback selection, attachment cards/comments, sandboxed same-origin image previews/refresh, and local request guards.

#### Wrap plain-text blocks in the web session transcript while preserving indentation and line breaks.

Add a Copy button to fenced blocks in the transcript.

## 0.37.1 (2026-12-15)

### Features

- keep new sessions' logs in shared cohort streams (#3441)
- extend self-compaction to Pytheas and Atlas (#3487)
- Stop a turn that keeps compacting without new input. A new `max_compactions_without_input` setting (global, per agent front matter, or `HARNX_MAX_COMPACTIONS_WITHOUT_INPUT`) ends the turn with the new termination kind `compaction_limit` after that many compactions since the last user prompt or steering message; one-shot runs exit with code 2, and sending another message to the session resumes it from the saved summary. Compaction summaries now also include a progress check that says whether the agent is progressing, stalled or looping. The shipped Pantheon agents, `coder` and the example agent set the limit (10 for `iris`, `hephaestus`, `sisyphus`, `atlas` and `coder`, 5 for the rest).
- Add a scoped HTTP review client and tools for URLs, submitted comments, replies and completion. The PR waiter can poll submitted feedback on an exact pushed SHA before a PR exists, with explicit channel failures and bounded executable waits for cloud bash.
- Add GitHub browser OAuth and scoped machine authorization to standalone `harnx-review`. Browser sessions and single-use, browser-bound PKCE flows are encrypted in shared NATS storage; rotating refresh and logout are coordinated across replicas. Repository reads require canonical immutable identity and Contents permission under both user and service credentials, including cached content. Machine keys use hashed, expiring repository/scope grants and cannot authenticate browser raw-content routes. Configure private ingress and `--auth-config`; absent configuration remains fail-closed.
- Add shared, commit-keyed annotations, explicit reviewer readiness and per-user viewed state to `harnx-review`. Bounded NATS CAS records fence stale edits, competing Submit selections and expired generations across replicas. Authenticated SSE invalidates both review and same-user viewed state, with bounded queues, authorization rechecks and reconciliation. Scoped machine URL/list/reply/resolve APIs expose only currently submitted feedback, support repeat non-consuming reads and reject oversized output explicitly. Saved quotes remain readable when pinned code is unavailable. No harnx session, runtime or native tool registration is required.
- Add the standalone `review-web` React and Pierre diff-review browser UI, packaged under `review-web-assets` with release, `cargo xtask`, and Docker image wiring for `harnx-review`. Supports OAuth login with draft preservation, split and unified diffs with context expansion, file and line annotations, shared comments with explicit author Submit readiness, replies and completion, per-user viewed state, live SSE invalidations, and retained annotations when snapshots expire.

#### New sessions keep their log in a stream shared by their agent's sessions of the same UTC day, so a NATS broker holds a few streams per agent per day instead of one per session.

New sessions write to `SESSIONS_<yyyymmdd>_<agent label>`, under a prefix their metadata record names. Existing sessions keep their `SESSION_<hash>` streams and expire as before; harnx reads, writes, deletes, sweeps and reports both layouts. The new layout needs nats-server 2.15 or newer on every server of the cluster; on 2.11 to 2.14 harnx warns once per process and keeps creating a stream per session. On nats-server 2.15 or newer, a new session for an agent whose name is longer than 100 bytes, or has a character other than an ASCII letter or digit, `-`, `_` or `/`, is refused with `cannot create a session for agent '<name>': <reason>`. Rename the agent to create new sessions. Sessions created earlier for an agent whose name is only too long keep working.

**Upgrade order:** every process that uses the broker, long-lived TUIs and `harnx-serve` included, must run v0.37.0 before any process is updated to this release. A process older than v0.37.0 takes a session in a shared stream for one with a stream of its own: it shows the session's transcript as empty, and the first time it opens or writes to the session, it creates that stream, a second log that other processes can then read in place of the shared one. To go back, deploy v0.37.0, which keeps reading and writing the sessions in shared streams; don't go back further while any exist. See "Upgrading to shared session streams" in `docs/nats/storage.md`.

Where NATS permissions are restricted, for example by a copy of the earlier permission sample in `docs/a2a-operations.md`, the worker's NATS user needs `$JS.API.STREAM.LIST`: without it both hourly GC sweeps fail, and old, empty shared streams and orphaned logs are never removed. Also grant the flow-control subjects the sample now includes, `$JS.FC.>` for the worker and `$JS.FC.KV_harnx_sessions.>` and `$JS.FC.KV_harnx_leases.>` for the A2A backend; without them a session log follower or KV watch stops after its first window of messages, whichever layout the session has.

`harnx info sessions` text output changes: the agent view's largest-sessions heading counts only the sessions it can rank, a line says how many sessions in shared streams it leaves out, and a count of one reads `1 session` and `1 cohort stream` instead of `1 sessions` and `1 cohort streams`. Each process caches up to 16384 session log locations (about 5 MB), up from 4096.

### Fixes

- update assistant-ui (#3438)
- update dependency @assistant-ui/react-markdown to v0.14.27 (#3442)
- bind actor requests to the authorized session incarnation (#3450)
- update rust crate nkeys to 0.6.0 (#3473)
- recover an invocation's reservation after a failed own-stream lookup (#3463)
- track repeated history reads in ResultRepeatGuard (#3478)
- align loop-guard replay with live withheld markers (#3484)
- Create Unix bash-tool capture directories with owner-only permissions before opening stdout or stderr logs. Private review output stays captured and available through normal results and log reads without exposing it to unrelated local users through shared temporary directories. Non-Unix deployments require equivalent inheritable filesystem ACLs; existing capture logs are not migrated.
- With access rules enabled, the HTTP server returns a retryable 503 if a session actor cannot confirm the session that was authorized for a prompt, approval, interaction, surface action, cancellation, or compaction. This includes first prompts that reserve a client-chosen session ID.
- Bound completed synchronous session_new and session_prompt replies with shared async response fitting and child-history recovery. Preserve control metadata, reject impossible identities before dispatch, and report completed-turn metadata overflow without rerunning child work.
- For sessions using the cohort log layout, when the server refreshes a session's history before answering a history request or subscription and finds that an entry the history needs has been purged from the session's log, it now treats this as a lost session identity rather than a history read warning: it retires the session's actor, and the next request for the session attaches a fresh one. When the session's record has also changed or been deleted, that change is reported instead.
- Bound complete Exa search and fetch replies with standard output policy, retaining oversized originals as session attachments when available and disclosing unretained previews otherwise.
- Retain complete transformed fetch sources for windowed model calls and bound selected previews with truthful selection, overflow and recovery notices; preserve script and image output.
- Bound model filesystem directory and glob listings after execution-context attestation, preserving whole paths, truthful omission notices and final-prefix progress across replay. Keep fitting output and script results unchanged. At the exceptional minimum boundary, omit optional narrowing advice only when needed to deliver the complete omission facts with unchanged metadata.
- `harnx dump session --check-loop-detection` now counts a withheld history read's "bytes left out" as the size of the output the live run replaced, not the size of the normalized history content it compared. The replay also treats a result from an ordinary tool that happens to carry `"loop_guard": "withheld"` as that tool's output, as the live guard does, so a fifth identical call with that result is reported as refused.
- Track repeated `harnx_agent_session_history_read` content across compactions, withholding repeated reads with a note instead of a pointer and counting them toward the repeated-results stop; `harnx dump session --check-loop-detection` reports withheld history reads.
- Enforce disk quotas when refreshing warm review caches or fetching exact commits. Rejected updates no longer leave oversized Git objects or refs available on subsequent requests. The next request rebuilds the discarded replica cache from verified GitHub objects; saved review feedback is unchanged.
- Keep fetched review repositories behind an owner-private cache root on Unix, including during staging. Reject existing roots with unsafe permissions, ownership or symlink paths before using cached data. Existing insecure caches require a fresh private location; non-Unix deployments must provision equivalent inheritable filesystem ACLs.
- Document standalone `harnx-review` deployment, two-replica NATS and prefix-preserving private mTLS ingress setup, credential and source-mode boundaries, packaging, agent client workflow, and isolated local startup verification.
- Distinguish GitHub primary and secondary rate limits from repository-access denial in review authorization, returning sanitized retryable errors and Retry-After hints without replaying writes or bypassing access checks.
- Stop review comments and replies from posting twice after a GitHub rate-limit cooldown. A read `429` no longer cancels a comment or reply that was already sent, and the review UI sends an `Idempotency-Key` header with each draft so a retried create or reply returns the original instead of adding a duplicate. Clients that omit the header keep the old behavior.
- Keep configured-local committed reviews browser-only, even when the same SHA is later pushed. Bind GitHub Contents access and fetched branch tips to the authorized repository ID. Upgrading pre-provenance replicas requires fresh Git caches and reopening committed reviews; ambiguous old reviews are not exposed as pushed feedback.
- Include generation-fenced review and viewed revisions in periodic review SSE reconciliation events, so browsers can avoid redundant authorized rereads when both revisions match applied state. Keep periodic leader reads, forced watch recovery and uncached authorization rechecks unchanged.
- Keep review and GitHub credentials out of generic Bash subprocesses; authenticate review templates with tool-scoped environment inheritance in both sandbox modes and keep environment values out of sandbox launcher arguments.
- Keep sandboxed command environment values out of the sandbox helper's startup environment and arguments. Pin helper selection before command invocation and transfer child-only values through private stdin, preserving scoped authentication and template precedence even with dynamically linked helpers.

## 0.37.0 (2026-12-12)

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
- Enroll eligible sessions in a sticky experiment cohort on first worker activation. Prepare matching variant patches before caller tailoring once per activation, sharing effective configuration between tool-server startup and execution. Preserve committed assignment through setup failures and definition changes; stop activation before work when enrollment cannot be committed.
- New sub-agent sessions inherit their trusted parent's experiment cohort in their first metadata record. Existing sessions and creation retries keep their original cohort without rereading parent metadata; hidden parent arguments cannot select a cohort.
- Accept named experiment patch declarations and reserve protected experiment lifecycle state in new session metadata, without repurposing existing custom experiment properties or extension values.
- Export `harnx.experiment.label`, `harnx.experiment.arm`, and `harnx.experiment.applied` OpenTelemetry attributes on agent-turn, logical model-call, and model-request spans for assigned sessions, including retries and helper calls, and document agent A/B experiment configuration, lifecycle, projections, telemetry, and rollout.
- `harnx-mcp-bridge --call-tool` now exits `0` when a successful tool returns a result over the byte cap. The direct call still can't keep the original, so stdout gets a bounded preview marked "original not retained" instead of an `isError: true` size error. The exit status follows the tool's own `isError`: an upstream error still exits `1`.
- Daedalus links HTML mockups and flow diagrams in plans and chat. UI mockups use the project's design system when available. HTML attachment links open in the default system viewer from the TUI and in a new browser tab from the Web UI. Clio includes the linked HTML files when publishing a plan snapshot to GitHub.
- `harnx-fetch-tools` model results now follow an output policy when the call passes none of `max_length`, `start_index`, `head_lines`, `tail_lines` or `max_output_bytes`. A page that fits (131072 serialized bytes by default) comes back whole, with no line limits; a larger one becomes a bounded preview with a structural outline or head/tail excerpt. Over NATS with a trusted session, the full presented text (for `fetch_json`, the complete pretty JSON) is kept as a session attachment that `attachment_read` can outline and `select` from. Calls that pass a window argument, image results and `bash` script results are unchanged. New flags: `--max-result-bytes`, `--result-shape`, `--no-retain-result`, `--no-result-outline` and `--tool-result-policy`.
- Add an attribution footer to GitHub comments that agents post through dedicated tools. Middleware `tool_input()` now includes the current `model` (as `client:model`). The example `github-token.yaml` gains a `github-mcp-attribution` middleware for the GitHub MCP comment and review tools. Pantheon adds `bash_gh_issue_comment`, `bash_gh_pr_comment` and `bash_gh_pr_reply`, grants them to Atlas and tells it to use them instead of `gh`. Pantheon and Coding declare the `github-attribution` middleware, and their prompts no longer forbid footers that tools add. Raw `gh` and `curl` posts get no footer.
- Cap `plans` `get_plan`/`get_task`/`get_note`, `grep_query` and `harnx_read_session_meta`/`harnx_write_session_meta` results at 131072 serialized bytes. Oversized plan documents return a Markdown preview with the plan or item URL to read through `attachment_read`; oversized grep reports return their head and tail with a hint to narrow the query; oversized session metadata is stored as a session attachment and previewed with its `cid:` URL, or marked not retained without storage. Results within the limit are unchanged and successful calls stay successful.
- `harnx-openapi-tools` no longer fails a successful call whose result is too large to return inline. When any reply shape (pretty JSON text, or compact text plus `structuredContent`) is over the cap, every caller gets a bounded text-only preview instead. Over NATS with a trusted session, the full result (pretty JSON of the sanitized envelope) is kept as a session attachment that `attachment_read` can outline and `select` from. Response bodies over their download limit (256 KiB for JSON) are still rejected with `limit_exceeded`, and results that fit are returned unchanged. New flags: `--max-result-bytes` (clamped to the reply limit), `--result-shape`, `--no-retain-result`, `--no-result-outline` and `--tool-result-policy` (globs match operation tool names).
- Cap script tool results at 131072 serialized bytes. Stderr is trimmed first; stdout that still doesn't fit is stored as a session attachment and replaced by an outline or excerpt preview with its `cid:` URL, readable with `attachment_read`. Oversized `json`/`mcp` previews drop `structuredContent`. Failures stay failures with bounded diagnostics, and `json` stdout cut by the capture cap is retained and labelled partial. `mcp` stdout is previewed, shown in failure diagnostics and retained only as the model would see it, without user-only content; `mcp` stdout that doesn't parse is never retained. Without storage the preview says the original was not retained.
- `harnx_agent_session_history_read` can search and page inside one earlier tool result. Pass the result's `call_id` with `view: "body"` to get the text the tool returned, as plain text rather than the YAML log entry. Add `grep` (a regex) and `context` for matching lines as `n: text` with context as `n- text` and `--` between blocks, `offset`/`limit` for a range of body lines, or `byte_offset`/`byte_limit` for a byte range (a single huge line switches to byte paging on its own). Every page ends with the exact arguments of the next one, and the whole response fits `max_output_bytes`. Scripts also get `structuredContent` with `status: "found"`, `rows`, `breaks_before` and `next`; when the scan stops before reaching the result it returns `status: "scanning"` and a `next` that carries on from there. For older sessions whose results were logged without call ids, `view: "body"` pairs a result with its call the way session replay does, so it never returns another call's output for an unanswered call; when a scan stops while that call's round is still open, `next` carries an `open_round` value to pass back unchanged, and the read checks it against the tool calls logged at that entry and refuses it if the log shows the round closed before `index_min`. A page of a result found by its id doesn't carry `open_round`, and grep reports `context_truncated` when it leaves out a match's leading context to fit. A body `limit` can name up to 100,000 lines, byte pages end on a whole UTF-8 character, and when a provider reused a call id the earliest result from `index_min` is read, with its entry in the reply's header.
- `harnx_agent_session_history_read` now fits its whole response as returned, including JSON escaping and the `structuredContent` copy a script gets, to `max_output_bytes` on every path: pages, `jaq` output, `entry_index` + `byte_offset` continuations and navigation. The default drops from 128 KiB to 32 KiB. Near the session's compaction threshold (measured the way compaction measures it, including a count a fallback model made) a read is also held to the larger of 4 KiB and a quarter of the room left, and the response says so in a `budget: {requested, applied, reason: "context_headroom"}` field; continuations keep the caller's own `max_output_bytes`. `<agent>_session_load` keeps its 128 KiB default.
- Structural outlines now show JSON/YAML container counts and sizes (`array[1000] 56.1 KiB`), list Markdown fenced code blocks with selectable JSON/YAML/NDJSON children (`Report > code[1]#/items/0`), and navigate NDJSON records (`/N`) and prose with line-start JSON values. `attachment_read`, `fs_read` and `read_exec_log` accept `language: ndjson` and `language: mixed`, and `attachment_read` detects these formats in `text/plain` attachments. Outline IDs from earlier versions are no longer accepted; take a fresh outline.
- Data past the 10,000-entry outline budget still gets a structural outline instead of a head/tail excerpt: a 600 KB array of 4,800 records shows `array[4800] 602.5 KiB` with its first rows, and NDJSON streams and mixed prose/JSON text with more than 10,000 values stay outlined. `select` now resolves any JSON Pointer in JSON, NDJSON and mixed text, including records and fields with no outline row (`/4799/name`). Large data trees are no longer capped at 200,000 syntax nodes; the two-second parse budget bounds them instead.
- Script tools can define `call_template` and `result_template`; invalid templates fail configuration loading with the tool name. OpenAPI operations can define `x-harnx-call-template` and `x-harnx-result-template`; invalid templates are dropped with a catalog warning.
- Oversized MCP wrapper results no longer turn into errors, and `harnx-mcp-bridge` and `harnx-mcp-remote` (shared, native and `--mcp-stdio`) now share output-policy flags (`--max-result-bytes`, `--result-shape`, `--no-retain-result`, `--no-result-outline` and `--tool-result-policy`). Oversized JSON, NDJSON, Markdown and mixed text previews use structural outlines by default; when the original can't be kept (no session, `--mcp-stdio`, attachment storage unavailable or a failed write), the reply is a bounded preview marked "original not retained" instead of `isError: true`, while an upstream `isError` is kept as is. Results whose `structuredContent` or metadata can't fit are returned as text with a link to the full stored JSON and keep their success status. Stored originals use a MIME type that matches their content (JSON, NDJSON, Markdown or plain text), and recovery hints only name `attachment_read` operations that work for that type.
- The TUI agent picker now lists up to five recent sessions recorded in the current folder, or in the same repository and branch, under a "Resume session:" header above the agents. Enter on one of them switches to its agent and session in one step. Suggestions load in the background, cluster by cluster, so the agent list still appears and accepts input immediately. Only sessions that recorded tool context (a bash or file tool ran in them) can match; other sessions still show up in the regular session picker.

#### Agents can now compact their own context at a point they choose, using a soft threshold and their own resumption notes.

A new per-agent setting, `compact_notice_tokens`, makes harnx add a `[Runtime note]` each time the request context crosses a new multiple of it (180K, 360K, 540K for `180000`). The note reports the context size, the thresholds, the share taken by tool results and the three largest results, and suggests compacting at the next natural boundary. Unset or `0` turns the notes off, and the setting is independent of `compress_threshold`. It exists only in agent config and front matter.

The new built-in tool `harnx_agent_session_compact`, enabled through `use_tools`, compacts the session with the agent's own notes. In `notes` mode no compaction-agent request is made and the notes stand in for the summary. In `summarize` mode the compaction agent summarizes the earlier history and the notes follow it verbatim. The tool rejects calls that wouldn't help: context well under the threshold, little to reclaim, empty or over-long notes, or other tool calls in the same round. It needs `harnx_agent_session_history_read` enabled. Threshold compaction is unchanged and remains the backstop.

Pantheon adds a shared self-compaction section on when to compact and how to write notes, used by Iris and Hephaestus. Both now set `compact_notice_tokens: 180000`, raise `compress_threshold` from 200000 to 600000, and list `harnx_agent_session_compact`. The raised hard threshold means longer sessions on these two agents send more context per request. The package now requires harnx 0.37.0: older harnx ignores the new key when it loads the agents, and `harnx validate` reports `unknown-key` for `compact_notice_tokens` and `unknown-tool` for `harnx_agent_session_compact`.

#### `harnx-mcp-remote` registers the remote server's tools directly on NATS by default.

This applies in every auth mode: no auth, `--bearer-token`, `--header`, mTLS and `--oauth-token-url` client credentials. Remote MCP servers no longer need `harnx-mcp-bridge` in front of them. The new default needs `--name` (or `HARNX_MCP_REMOTE_NAME`) and runs under a harnx worker, which supplies `HARNX_SERVER_SCOPE` and `HARNX_NATS_URL`. It keeps what the bridge gave you: `--enable-tool <glob>` filtering, attachment overflow for large results, and the upstream's `instructions_template`. The `--tools-list-patch`, `--tool-call-patch` and `--tool-result-patch` flags work here too. The tool catalog is read once at startup, and the worker abandons a launch that hasn't registered within 15 seconds, so a slow token endpoint or handshake can leave the server unavailable.

**Breaking:** `harnx-mcp-remote` no longer runs as a stdio proxy unless you pass `--mcp-stdio`. Add the flag to stdio MCP host configs such as Claude Desktop. Configs that wrap `harnx-mcp-remote` in `harnx-mcp-bridge` should drop the bridge, run `harnx-mcp-remote` directly with `--name`, and move any `--enable-tool` flags to it. `--mcp-stdio` can't be combined with `--credentials-key-file` or `--enable-tool`.

The startup log line of shared mode and the non-OAuth `--mcp-stdio` proxy shows only the `--url` origin instead of the full URL.

`harnx validate` now says that `harnx-mcp-remote` lists tools from a live remote server, which offline validation does not contact, instead of saying it needs user credentials.

#### Add explicit `on_overflow: error` to native filesystem, attachment, command/log and built-in Bash tools.

Selected content now fits its byte budget or fails instead of returning a successful preview, including script and structural reads. Known capture loss fails explicitly. Command output-delivery errors retain execution status and available log recovery: execution may already have caused side effects. Existing overflow modes and fixed-policy templates are unchanged; MCP bridges and transport limits remain independent.

#### Align exported OpenTelemetry span names with GenAI semantic conventions and add opt-in prompt, reply and tool content capture.

**Breaking change for trace queries and dashboards:** Exported span names changed from `llm_request`, `tool_call` and `agent_turn` to `chat {model}`, `execute_tool {tool}` and `invoke_agent {agent}` (falling back to the bare operation when empty), alongside `gen_ai.operation.name`, `gen_ai.provider.name`, `gen_ai.tool.name`, `gen_ai.tool.call.id`, `gen_ai.agent.name` and `gen_ai.conversation.id`. Update queries such as `operation_name = 'llm_request'` to `(operation_name = 'chat' OR operation_name LIKE 'chat %')` (or `gen_ai_operation_name = 'chat'`). Rust internal span names (`llm_request`, `tool_call`, `agent_turn`), `llm_call`, `tool_exec` and `agent_activation` are unchanged.

Prompt, reply and tool payload capture is off by default and enabled via `OTEL_INSTRUMENTATION_GENAI_CAPTURE_CONTENT` (or `OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT`) and per-kind overrides `HARNX_OTEL_CAPTURE_LLM_INPUT`, `HARNX_OTEL_CAPTURE_LLM_OUTPUT` and `HARNX_OTEL_CAPTURE_TOOL_CONTENT`. Captured JSON-string attributes stay valid JSON within `HARNX_OTEL_CAPTURE_MAX_BYTES` (default 64 KiB, clamped to `[1024, 262144]`), report original byte sizes and truncation flags, exclude credential tools by suffix (plus the exact name `environment`) and treat plain tool-role text, which names no tool, as excluded, replace recognized inline binary data (MCP image/audio `data`, `blob`/`base64` fields, base64-encoded `content`/`data`, and recognized `data:` URI payload runs) with placeholders (only the run of URI characters after a `data:` URI's comma is replaced, so in prose text after a space, quote, bracket or other delimiter is exported, while a string or URL query value that is a single URI has its payload replaced through to its end; percent-encoded `data%3A` URIs and raw base64 inside MCP text or `_meta` are not recognized, though JSON held in such text is redacted like any other value), leave UI content the model never receives out of `chat` spans and client-only blocks out of `execute_tool` spans, omit middleware-injected `call_next` arguments, withhold system instructions and input messages from title requests (their tool definitions and reply are still captured), auto-size export batches unless `OTEL_BSP_MAX_EXPORT_BATCH_SIZE` is a positive integer, and forward switches only to trusted child processes. See `docs/tracing.md` for details and privacy caveats.

#### Add configurable plans read budgets, complete-or-error reads and concise list body previews.

All six plans getters/lists accept positive `max_output_bytes` and `on_overflow`
controls. Getters select literal body lines with `head_lines`/`tail_lines`; lists
reject line controls and fit whole-record prefixes with truthful continuation in
non-error modes. `error` requires the selected document or ordinary page intact,
including script callers. Budgets count complete serialized response envelopes.

Note/task getters now default to 16 KiB; plan getters and all lists default to
128 KiB. Both note and task lists return only the literal first body line, capped
at 200 Unicode scalar values, without trimming or ellipses. Use getters for full
bodies and explicit sufficient budgets plus `error` for complete machine reads.

Structured reads no longer duplicate their full JSON in text; read
`structuredContent`. Overflow previews have distinct `{status:"preview", preview,
recovery}` objects instead of partial documents. Text callers retain their
rendering path. Native transport limits still apply; independent MCP bridge
preview policies remain outside this complete-or-error guarantee.

Ship with the Pantheon full-data consumer migration: older consumers can hit smaller
defaults, while complete-read consumers need these flags. Mutation schemas and compact write
confirmations are unchanged.

#### Simplify opt-in trace content capture to bounded, faithful telemetry.

Follow-up to the GenAI content-export change: replace known binary/media fields and inline images with byte-count placeholders to save storage, while preserving ordinary prose, reasoning, names, map keys, schema literals and remote URLs. Remove arbitrary URI scanning, recursive JSON-in-string interpretation and key rewriting. Restrict UI omission to actual tool-result carriage, and restore pre-existing live compaction prompts independent of trace settings. Named credential-tool exclusions, model-issued rather than middleware-injected arguments, size caps and metadata, GenAI attribute shapes, exporter batch sizing and trusted-child forwarding remain. No general secret-redaction guarantee is provided.

The earlier breaking exported span rename remains: `llm_request`, `tool_call` and `agent_turn` export as `chat {model}`, `execute_tool {tool}` and `invoke_agent {agent}`. Update queries and dashboards accordingly; this follow-up doesn't introduce another rename.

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
- Shorten the Bash tool's image instructions to keep the guide within its prompt budget.
- Validate selected Bash output rows before rejecting malformed UTF-8 elsewhere in a fully captured stream. Strict foreground commands, retained-log reads, and running or finished command reports now accept clean positional windows while still rejecting malformed selected rows, ambiguous grep selections, unreadable captures, and retained sources above the independent input ceiling.
- Count working-directory metadata and final server provenance against strict native Bash command-report budgets. Output overflow remains separate from execution failure and retains command status, exit code and log recovery references.
- Allow Python scripts that call tools to use `from __future__` imports while preserving their traceback line numbers.
- The built-in compaction prompt, and the example compaction agent, ask the summarizer for a "Sources worth reloading" section: at most 15 one-line entries, each with what the source is, what it established and its `call_id`, copied exactly from the transcript's `<tool_result call_id="…">` attribute or from the earlier summary's section. Entries carry forward across compactions, merged and pruned to the cap, and the section says how to reread one with `harnx_agent_session_history_read` and `view: "body"`, how to continue a scan that stopped (`status: "scanning"`, or a text reply saying the scan stopped), and how to target a listed entry with `index_min` when a `call_id` repeats.
- The compaction transcript now gives the summarizer a `call_id` on each typed `<tool_call>` and `<tool_result>` (when the id is usable and the result was actually logged under it; a placeholder replay made up for a lost result gets none) and a `bytes` size on each typed `<tool_result>`, so a summary can point back at results worth rereading with `harnx_agent_session_history_read`.
- Fix a write to a session that was deleted within the last hour creating a leftover stream for it. The write is now refused as "deleted", and so is a read that would have created the stream.
- Enforce strict filesystem image response budgets after native execution-context provenance is attached.
- Allow strict filesystem text reads to return valid positional windows when malformed UTF-8 is confined to excluded rows. Keep full-source validation for grep-dependent selection, reject malformed selected rows, and validate grep syntax on empty files in both Model and Script results.
- Keep source-line totals consistent with sparse grep selections in strict filesystem reads, and report empty files separately from files with no matching lines.
- Run `cargo xtask test` to reuse passing results for unchanged packages during local development. Use `--force` to rerun all affected packages.
- Fix native harnx-mcp-remote mode to honor --healthz-addr and --metrics-addr, with CLI values taking precedence over environment variables.
- Preserve blank rows and accurate selected-line bounds in strict native file and log reads, retain file-window omission notes, and honor zero-byte strict attachment budgets without raising them.
- Fix a prompt, interrupt, compaction request or surface action sent through `harnx serve` being accepted for a session that was deleted and created again under the same ID in the instant before the write. The write is now refused, and a write to a session that was already deleted no longer creates a log for it.
- Fix the orphan stream sweep (the hourly session GC and `harnx delete orphan-streams`) deleting a session that was created in the instant between the sweep's last check and its deletion. The deletion now checks the session's record as its first step and leaves a session that has one.
- Fix the orphan stream sweep (the hourly session GC and `harnx delete orphan-streams`) trusting a stream's age and message count from a reply sent while the stream had no leader. During an election any replica answers `STREAM.INFO` from its own store, so a lagging replica could make a recently written `SESSION_` stream look idle. The sweep now counts such a reply as an error and leaves the stream for a later pass.
- Report a bash tool script as timed out, not failed, when its run deadline passes during a Python host function call.
- Refresh model availability and pricing from LiteLLM, including new Bedrock models and the removal of Gemini 2.5 Pro and Flash from the Gemini catalog.
- Discard cached server state when an observed session is deleted or recreated. A new owner reusing the same session ID no longer receives the previous owner's pending interaction or private URL challenge; stale attachments retire and a fresh attachment reads the new session.
- Point agents at searching an earlier tool result before reloading it. The repeat-guard pointer and the list of earlier results now give a `view: "body"` + `grep` search for each result with a call id, then the bounded history read of the call and result; rows without a call id keep the read arguments alone. The list stays within 6 KiB and 40 rows including its guidance. The post-compaction recovery note tells the agent to rely on the summary first and to search a result for a detail instead of reloading it; notes written by earlier versions are still hidden in display views.
- Reduce server attach and follow memory by retaining history descriptors instead of full transcripts, streaming existing snapshots with backpressure, and bounding remote advisory buffering. Preserve snapshot schema, prompted initial-attach behavior, compaction, cancellation and prompt-specific completion. Wake-up event subscriptions no longer fetch transcript payloads. Standalone history APIs and worker execution sessions keep their existing materialized contracts.
- Bound strict retained command-log input reads to 4 MiB per stream and validate selected available stdout/stderr in running script wait/status reports. Keep ordinary script status-only output unchanged; strict output failures retain command status and log recovery references.
- Keep session-wide server cancellation within its existing two-second budget by reading only the retained log tail initially and bounded newer rows after append conflicts. Unreadable historical entries no longer prevent stopping a session with a healthy tail.
- Remove the stray leading space when a long prompt wraps at a word boundary in the terminal composer.
- Regenerate session titles on events instead of a timer: the first title waits until the conversation reaches about 1,000 tokens, then titles update at every final reply, after every compaction, and when a tool loop grows by `title_update_threshold` tokens. Waiting on a sub-agent no longer causes title requests by itself. The `title_update_interval_secs` setting is removed; old configs still load, and `harnx validate` reports the key as unknown.
- The TUI attachment picker now opens with Ctrl+O instead of Ctrl+A, so Ctrl+A moves the cursor to the start of the line again in the input editor.
- Fix a worker stopped with SIGTERM sometimes leaving its session to wait out the 30-second activation ack wait before another worker picked it up. On a named NATS cluster, the worker flushed a different connection from the one that carried its activation NAK, so the process could exit with the NAK still unsent. Shutdown now flushes the activation consumer's own connection.

#### Read complete review and publication records, not discovery previews.

Plan-note review readers request explicit sufficient plans budgets with `on_overflow: error` on every page, check document identity and body, and distinguish missing required notes from read failures. Follow complete continuation chains before synthesis or publication; unresolved read failures remain gaps in partial results, never evidence for a complete verdict. Publication uses full getters rather than first-line task/note list previews. Structured script reads consume `structuredContent` without duplicate text.

Ship Pantheon and the native plans server together with harnx 0.37.0+, the first Rust release containing these flags. Pantheon's minimum matches that pending minor release. Explicit application budgets do not bypass native broker/journal limits or the independent final model-output cap; MCP preview replacement and beyond-transport document paging remain outside this guarantee. The upstream plan-note workflow replaces the removed review-save helpers; no file-backed review store or validation helper is restored.

## 0.36.2 (2026-12-02)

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
- Read outlines and original sections, symbols, or JSON/YAML blocks from text session attachments and rendered plans with `attachment_read`. Use MIME language detection or an explicit language hint, content-bound IDs, and bounded outline/selection paging. Filesystem and attachment reads share the same structural navigation engine.
- Automatically offer bounded, actionable outlines for oversized model-facing file, text attachment and command output when the format is recognizable. Use `on_overflow: head_tail` for ordinary truncation or `outline` for an explicit outline preference. Explicit selections and script reads keep their existing behavior. Command outlines navigate retained originals without rerunning commands.
- Compaction summaries keep more of what tool results said, so agents have less reason to read the same files again after each compaction. The summarizer now sees the text each tool result gave the model (up to 32,000 characters per result; the oldest results are still dropped when the summarizer's own window is full) instead of the one-line summary written for the person watching, and the compaction prompts ask it to keep what those results showed. History reads no longer get "unchanged result" pointers, which nested. Agents can set a default `compress_threshold` in their front matter; a session override still wins, and the threshold stays capped at 90% of the model's input limit. Pantheon's research agents (Pytheas, Librarian, Zosimus, Oracle) and its 12 review Muses default to 800,000 tokens, and the other agents to 200,000.
- Navigate JSON and YAML with fs_read outlines and exact JSON Pointer block selection. Bundled grammars expose mapping keys, sequence indices, value kinds and source ranges without scalar values in signatures. Selections retain source formatting and comments, duplicate keys require disambiguation, and YAML document streams, literal aliases and unsupported mapping keys have explicit behavior.
- The script-mode `bash` tool takes `env`, a list of `{name, value}` pairs exported into the script before it runs, so a model can pass a long prompt or file content to a script as `"$NAME"` (or `os.getenv("NAME")` in Python) without shell escaping, and its call row shows the script with only each variable's name and size.
- The script-mode `bash` tool now honours a shebang on the script's first line. `#!/usr/bin/env python3` (or `python3`/`python`, directly or through `env`, including `env -S`) runs the whole script as Python in the embedded interpreter, with `tools`, the `env` parameter and traceback line numbers working as they do for `python3 <<'PY'`. A `bash` or `sh` shebang, or none, runs as Bash as before. Any other interpreter is refused with a recoverable error before the script runs.
- A `bash` script can now show an image to the model by printing it. When an inner tool call such as `fs_read` or `fetch_markdown` returns an image and its `[attachment: …]` marker line reaches the script's stdout, and the script exits 0, the `bash` result carries the image after the text report, as a direct `fs_read` would. Redirecting or capturing the output (`> /dev/null`, `$(…)`, `-o json`) keeps the image away from the model. Up to 8 images per run, 5 MiB each and 20 MiB in total; a failed script shows none, and the report says how many weren't shown.
- Browse a bounded chronological outline of the active session's archived history, then read an entry or outline/select an explicitly addressed message or tool-result field. History IDs bind session identity and the exact call projection; source continuations preserve original text and fit the full model/script response budget.

#### Navigate Markdown, Rust, TypeScript/TSX and Python with fs_read outlines and targeted section/symbol reads.

Outlines expose bounded hierarchies, signatures, source ranges and snapshot-bound identifiers. Selection includes Markdown subtrees and code documentation/attributes, reports ambiguous or stale references, and supports byte continuation. Grammars ship in the binary and indexes cache working-tree content. Agent discovery guidance uses structural navigation selectively while preserving mandatory instruction loading.

#### Trace spans now account for every model request, streaming or not, so a local OTLP backend such as OpenObserve can total usage and cost per session, agent, model and call purpose.

A new `llm_call` span covers each logical model call (a turn's reply, a title or a compaction summary), and each provider request inside it gets an `llm_request` span with its attempt number, the model actually used, its outcome, time to first output, the token usage the provider reported and the estimated cost. Streaming requests now record usage and cost too, and a request without reported usage, with only part of it, or with an incomplete price says so instead of showing zero or a full cost. When OTLP export is on, a frontend gives its local worker up to 3 seconds to flush spans when it exits, so one-shot `harnx prompt` runs no longer lose their traces. `harnx-mock-llm` scripts can report token usage per turn. See `docs/tracing.md` for the attributes and a direct-to-OpenObserve setup.

#### Add repeatable `--tools-list-patch`, `--tool-call-patch`, and `--tool-result-patch` CLI flags to `harnx-mcp-bridge` and `harnx-mcp-remote` (native NATS and stdio proxy modes) so operators can rewrite MCP tool listings, calls, and results per message using hardened `jaq` expressions.

Patches compile at startup with host-effect builtins, global variables, and imports disabled, enforce bounded expression/document sizes and depth, and report sanitized errors without quoting expressions or message values. Credential protections (native redaction and client-credentials proxy safe error replacement) run on the original upstream result before `--tool-result-patch`.

#### Stop agents from fetching the same large tool results again after every compaction.

`harnx_agent_session_history_read` now returns a bounded page (128 KiB by default, with `head_lines`, `tail_lines`, `max_output_bytes` and a continuation), where one call used to return every matching entry in full, and a `call_id` parameter reads one earlier call or result. Its `type` parameter is now `types`, a list, each entry's `text` is the log entry as YAML, and unknown parameters are rejected. After a compaction the summary lists the large results it removed with the arguments that read each one back. A large result the agent already had before a compaction is returned once more with a note and after that as a pointer to the earlier one, and a turn that keeps asking only for results it has been pointed to ends as a repetition stop. `loop_detection.repeated_results` turns the list, the pointers and the stop off, globally or per agent, and `harnx dump session --check-loop-detection` reports what they would have done to a stored session.

#### A script tool can now describe its result for `bash` scripts. With `output: json`, `output_schema` lists the result's fields under `FIELDS (-o json)` in `help <tool>`, and `script_output` gives the tool's command a shell form (the field it prints, its stderr and its exit status), as native tools have. The new `output: mcp` lets a body print an MCP tool result: the model reads its `content`, and scripts read its `structuredContent`.

Two changes to existing `output: json` tools called from the `bash` tool: Python now gets an array or a number as that value instead of its JSON text, and an object with a `content` or `structuredContent` key is treated as data, not as an MCP result.

#### Render shared tool-server instructions once per model request and reduce repeated subagent tool documentation.

Native tool servers can register a Jinja instruction template, rendered when their tools are selected directly or through Bash code mode. Subagent session tools share one delegation guide across all targets while retaining full CLI/MCP help, parameter contracts and target deadline guidance. Bash code mode uses the same mechanism for its language guide, and compaction estimates account for the compact definitions plus shared instructions.

### Fixes

- make reusable Responses instructions cache eligible (#3105)
- don't read stdin when the prompt is given as arguments (#3134)
- use provider counts for context budgets (#3141)
- keep plan and file mutation results compact (#3156)
- make review fixtures portable on Windows (#3182)
- keep what tool results said so agents stop re-reading (#3189)
- queue a session's fenced appends instead of racing them (#3214)
- The `bash` tool report now lists files a script left in its in-memory filesystem under a `discarded_files` header (first five, long names shortened, plus a `discarded_files_omitted` count), and the tool description says that filesystem is discarded when the script exits.
- Make reusable GPT-6.2 Responses instructions eligible for prompt caching by placing them first in developer input on first-party OpenAI and Codex endpoints. Preserve legacy and custom endpoint behavior, and add a `responses_instructions` compatibility override. Codex retains only a small required top-level fallback instead of duplicating the full prompt.
- Plan mutations report a confirmation, document URL and line counts without echoing document content. File mutations default to a change summary for direct calls as well as scripts; request `diff: "full"` for the full diff.
- The fetch tools now take `headers` as a list of `{name, value}` entries, so OpenAI strict mode can send all six fetch tools strict. A header name given twice (ignoring case) is rejected as a recoverable error. The older `{name: value}` map is still accepted.
- A turn that runs many tool calls in parallel no longer fails with "session log tail kept moving while appending". The worker now records the round's results one at a time instead of letting them race for the end of the session log, and finds where the log ends with one read instead of reading the whole session for every result.
- `harnx prompt "text"` no longer hangs when stdin is a pipe nobody closes, as it is under agent shell tools, CI steps and `ssh`. Prompt arguments now leave stdin unread. Without arguments, harnx still reads the prompt from piped stdin, and says on stderr what it is waiting for if nothing arrives within five seconds.
- Use provider-reported context tokens for automatic compaction and session context usage, estimating only newly added content. Keep the default threshold at 150,000 actual tokens, so long sessions compact earlier. Retain the latest context count across session reloads and improve fallback estimates for code, JSON and reasoning.
- The script-mode `bash` tool's description is about a third shorter: it names the notable commands instead of listing every builtin and drops Bash idioms and limits a model doesn't need spelled out.
- Sub-agent `session_new`, `session_prompt` and `session_send` now take `metadata.variables` as a list of `{name, value}` entries, so OpenAI strict mode can send these tools strict. Omitting the list keeps stored variables, a supplied list replaces them, and `[]` clears them; a name given twice is rejected without dispatching. The older `{name: value}` map is still accepted.

#### `bash_exec` and `bash_spawn` take `env` as a list of `{name, value}` entries.

This lets OpenAI strict mode send both tools strict. A variable named twice is rejected as a recoverable error, like an invalid name, and only `{name, value}` objects count as entries. The older `{name: value}` map and `null` are still accepted. The shipped proxy-auth middleware and the example credential middleware accept either form and forward the list form; the credential middleware rejects malformed or repeated entries before the provider's values replace them.

Custom middleware that edits `env` on `bash_exec` or `bash_spawn` now receives the list form from model calls and must stop treating it as a map. `docs/middleware/configuration.md` (section "Bash env is a name/value list") shows how to handle both forms.

In bash scripts, a tool parameter that is a list of `{name, value}` strings is now a repeated `--flag NAME=value` option, split at the first `=`: `bash_exec --env FOO=bar` or `fetch_fetch_markdown --headers Accept=text/html --headers X-Token=abc`. A value without `=` or an empty name is a usage error (exit 2) that doesn't quote the argument. `help <tool>` shows `[--env <name=value>]...`, and `--json` and Python `tools.NAME(...)` still take the list of objects.

## 0.36.1 (2026-11-29)

### Features

- support mTLS for schema fetching (#3090)
- support stable OpenAPI 3.1 and 3.2 specifications (#3091)
- Add opt-in mTLS for OpenAPI schema fetching with paired `--spec-tls-cert` and `--spec-tls-key` PEM files, independent of API client identity.
- Support stable OpenAPI 3.1.x and 3.2.x specifications alongside Swagger 2.0 and OpenAPI 3.0.x, including JSON Schema 2020-12 input constraints and OpenAPI 3.2 QUERY and custom HTTP methods. Document the supported subset and reject unsupported schema scopes, dialects, and streaming request encodings before hosting.

### Fixes

- update rust crate a2a_lf to v0.4.3 (#3079)
- update rust crate a2a_pb to v0.4.0 (#3083)
- update rust crate a2a_server_lf to v0.6.0 (#3086)

## 0.36.0 (2026-11-29)

### Breaking Changes

- Python in scripts calls tools as tools.NAME(...) (#2966)

#### Python in scripts now calls tools as `tools.NAME(...)`, in the `bash` tool, in a script tool's `python:` body, and in middleware and hook scripts.

`call_tool(name, args)` is removed from every Python context, and a script that still uses it fails with `NameError`. Convert a call by passing the tool's schema properties as keywords: `call_tool("x", {"a": 1})` becomes `tools.x(a=1)`. Required properties may also be positional, a property name Python cannot spell is passed as `**{"from": 1}`, and a tool whose name is not an identifier or is chosen at run time is `getattr(tools, name)(**args)`. A script that can call tools cannot start with a `from __future__` import.

Upgrade the `coding` and `pantheon` packages together with harnx (`harnx-pkg update`). An installed older package on a newer harnx fails its `proxy-auth` middleware with `NameError: name 'call_tool' is not defined`, and because that middleware denies on error, every `bash_exec` and `bash_spawn` is refused until the packages are updated. A newer package on an older harnx fails the same way on `tools`.

A wrong tool name raises `AttributeError` and a wrong argument raises `TypeError`, before the tool is called. A keyword the tool's schema does not list is now a `TypeError`, unless the schema allows additional properties or lists no properties at all; `call_tool` passed any object through. In the `bash` tool a call returns what the tool's command prints with `-o json` as a dict, or its text as a string, and a tool failure raises `RuntimeError`. In script tool bodies, middleware and hooks a call returns what `call_tool` returned there. In middleware a tool's own error comes back as a result marked `is_error` (or `isError`) that the script must check, and only a call that cannot complete ends the run. `help <tool>` shows the call on a `PYTHON` line. The shipped `coding` and `pantheon` middleware are converted. The old limit of about 95 Python invocations per script no longer applies.

### Features

- help lists the fields of a tool's JSON result (#2914)
- report a change at a chosen level, a one-line summary in… (#2930)
- assess simplicity and test value in reviews (#2975)
- add harnx validate to check config before deploying (#2961)
- add previews and pending file controls (#2989)
- report script usage with harnx info script-usage (#3029)
- The TUI no longer locks navigation behind a pending middleware confirmation. While the confirmation tray is open, `Esc` (or `↑` from an empty note) browses the transcript, plans, and linked documents with the usual navigation keys; the typed note and composer draft are preserved and restored when you return. Browsing is read-only while a request is pending — `Enter` opens items and links but never answers, edits/deletes/rewinds/inserts are refused with a footer notice, and `Ctrl+C` keeps its interruption behavior. A request that arrives while you are reading keeps the open view focused with a one-line pending hint; answering a child from an open child view shows the tray at the bottom of the screen with the child view above it. After any return to the tray from reading, decisions stay refused until two seconds pass without a keypress or paste, so a held `Enter` cannot cross from reading into an approval. This also includes the composer-side transcript browsing shipped with it: `Esc` in the composer enters transcript navigation without losing your draft, and `↓` past the last item or `Esc` again returns to it.
- `session_load` now returns the child session's current metadata as a `metadata` field next to the transcript page: identity, title, session properties (with the recorded web URL whole or omitted), and observed repositories. The projection is safe (no execution overrides, raw extensions, or worker-resolved defaults), reflects current session state even for a prompt-scoped page restricted to an older turn, and stays a pure read — no activation, resume, repair, or mutation. A missing metadata record reads as `metadata: null`; a broker failure is an error. Stored variable values are opt-in via `include_variables: true` (default false) and returned only as bounded previews: at most eight key-sorted entries, each with a head/tail clip capped at 256 escaped JSON bytes plus exact `total_bytes`/`omitted_bytes`, and a `variables_summary` of total/returned/omitted counts. The whole metadata field is capped at min(4096 bytes, a quarter of the read budget) measured on the compact serialized JSON, degrading to a `{"truncated": true}` marker and then to omission. Optional metadata and optional progress never stall, overflow, or consume a cursor: the same loaded window is refitted with them reduced or dropped, and only a mandatory-only page that cannot deliver usable content returns a recoverable error asking for a larger `read.max_output_bytes`. (issue #2970)
- Parent agents can now set a sub-agent session's title, stored variables, and session properties through the `metadata` argument of `session_new`, `session_prompt`, and `session_send`. On a created session the requested state lands in the first canonical metadata record; on an existing session title, variables, and properties apply together in one revision-guarded update before the prompt is dispatched. The argument is strict — execution overrides, raw extensions, unknown fields, and read-only identity properties are rejected before anything is reserved or mutated, and an invalid or conflicting update dispatches no prompt. Updates are replay-safe rather than transactional: a retried call never resets metadata the child edited after the original update, a revision conflict returns a recoverable error, and a dispatch failure after a successful update leaves the update in place. Stored variables are replaced wholesale when supplied (including an empty map, which clears them) and are not reloaded by a turn that is already running. (issue #2970)
- Add opt-in `--session-id-header <NAME>` and `--user-id-header <NAME>` flags to `harnx-openapi-tools` so API operation requests can carry opaque correlation labels from trusted NATS invocation context alongside machine credentials: the stamped session owner/operator `user_id` (not necessarily the prompt sender) and the session's local correlation ID (never the storage key or agent name, and not guaranteed to be 6 characters or globally unique). Missing, empty, or non-header-safe (non-ASCII, control, or whitespace-padded) values are omitted without error (non-header-safe values log a value-free warning), and MCP-hosted calls (`--mcp-stdio`, `--mcp-http`) carry no identity so neither header is sent. Configured names are removed from model-facing tool schemas, model-supplied values are rejected before any API request, startup rejects invalid names and collisions with fixed, allowed, blocked, client-owned (`Accept`, `Accept-Encoding`), or spec-credential headers (without `--spec-patch` masking), `TRACE` operations are blocked whenever either flag is set, and identity headers are added only to API operation requests (not startup spec fetches or OAuth token acquisition/renewal). Enabling `--session-id-header` or `--user-id-header` requires NATS publish ACLs limiting who may send tool calls on call subjects to trusted dispatchers, and whenever HTTP input supplies the forwarded identity, verified identity sources with no route around that check. Operator opt-in is server-wide configuration rather than end-user consent and sends user-correlated data to `--base-url` (recipients or intermediaries may retain IDs, and disabling forwarding does not remove copies already sent); it supplements rather than replaces machine credentials and does not redact echoed values from success/error results or NATS journals. (issue #3067)
- Browse, preview, and remove pending attachments in the TUI and web client. Ctrl+A opens a configurable TUI file picker, and pending files appear above the message input with keyboard navigation and confirmed removal. Web attachments gain a preview dialog and removal confirmation. Unsent attachments remain local to the composing client.
- `attachment_read` answers scripts with structured paging results: clean text on stdout, cut-off and continuation notices on stderr, and `next_byte_offset`/`end_of_content` fields in byte mode (plus `url`, `content_type`, `byte_offset`, `total_bytes`). Line mode in a script drops the silent 250/750-line window and the in-band truncation markers: explicit `head_lines`/`tail_lines` keep their caps with an "N lines left out" note, the byte cap keeps whole lines and names the continuing `offset`, and grep reports the lines it dropped. `attachment_create` in a script keeps its confirmation line on stdout and adds `url` and `mime_type` fields for `-o json` and Python. Images, binary errors and direct model calls are unchanged. A full 128 KiB page behind the MCP bridge still exceeds its result limit (#2984); scripts there must page smaller.
- Adds two operator commands for broker-side session storage: `harnx info sessions --cluster <cluster>` reports read-only storage statistics for a whole cluster, one named agent, or a single session (text or typed `--json`), and `harnx delete expired-sessions --cluster <cluster>` runs a bounded, guarded retention cleanup pass on demand with `--dry-run`, `--days`, `--agent` and `--max` (default 100). Both use an explicit cluster key from `nats_servers/`; neither changes worker cleanup policy, retention configuration, or any stored setting. The shared marker-decoding fix behind the stats snapshot also stops a server-expired (TTL) session-metadata marker from aborting bulk session listing, which the periodic worker's own cleanup read path shares, so worker cleanup no longer fails on that marker.
- Add `harnx validate` to check a config directory or package before deploying, and `--list-tools` to every tool server.
- Native tool servers accept `--list-tools` (with `--format text|json`) to print the tools they advertise and exit without a NATS broker.
- `harnx-mcp-remote` (stdio proxy) can now authenticate to an upstream MCP server with an OAuth 2.0 `client_credentials` grant: pass `--oauth-token-url` (or `MCP_REMOTE_OAUTH_TOKEN_URL`) with `--oauth-client-id` and `--oauth-client-secret-file`, and the proxy validates endpoints lazily on first connect, exchanges the grant with a 30-second total deadline on the first authenticated request, caches tokens in memory only, refreshes inside the 60-second pre-expiry window (or only on an identifiable HTTP `401` when `expires_in` is omitted), and replays `POST`/SSE `GET` at most once on an identifiable `401` (failing closed on statusless malformed challenges). The mode is opt-in and conflict-checked (`--bearer-token`, custom `Authorization` headers and native mode are rejected), requires `http`/`https` with HTTPS or loopback on both endpoints unless `--insecure` (which waives endpoint HTTPS policy only, not TLS certificate verification), refuses URLs with embedded credentials, ignores system proxies and redirects, and shares the configured TLS identity/CA between the grant and MCP clients. Upstream failure text on failed tool results (`is_error: true`), JSON-RPC errors and connect/recovery failures is replaced with static diagnostics (successful tool output passes through unchanged), token errors return only static text, known HTTP status and allowlisted OAuth codes, stderr is restricted to app-owned targets and OTLP excludes `rmcp`, `reqwest`, `hyper` and `hyper_util` (exact targets and `::` descendants) in this mode, and plain proxy and native mode defaults are unchanged.
- `help <tool>` in a `bash` script now lists the fields of a tool's `-o json` result under `FIELDS (-o json)`, for the file, `bash`, command-template and fetch tools and, through `harnx-mcp-bridge` and `harnx-mcp-remote`, for any MCP tool that declares an `outputSchema` (its top-level fields).
- Add `harnx info script-usage`, a read-only report of how agents use the script-mode `bash` tool across stored sessions, covering inner versus direct tool calls, script failures, bytes and tokens per turn.
- `harnx-serve`'s `POST /v1/agents/{agent}/sessions` now accepts an optional JSON body with the same shape as the metadata PATCH (`title`, `variables`, `overrides`). The supplied fields are stored in the session's canonical metadata when the reserved ID is first created, so the session is never briefly visible without its intended settings. A bodyless POST keeps reserving with the configured defaults, and a creation title is only marked manual when the body says `"manual": true`, which suppresses later generated titles.
- Add `harnx-openapi-tools`, a standalone server that exposes Swagger 2.0 and OpenAPI 3.0 operations as tools, with configured API credentials and OAuth client-credentials support.

#### The bash tool's `exec`, `spawn`, `wait` and `status` and the file tools' `write`, `edit`, `insert` and `re_replace` take a `diff` option with the values `none`, `summary`, `files` and `full`, which sets how much of the change they report.

A direct call defaults to `full`, as before. Inside a `bash` script the default is `summary`: one line on stderr with the change's size and the `git diff` command that shows it, where a file write used to print the whole diff on stdout. A script's file writes now print a one-line confirmation on stdout. `none` takes no snapshot, so there is nothing to roll back to. The two ids on a summary line are the snapshots before and after the change, and adding `--binary` to the line's command and piping it into `git -C <repo> apply -R` undoes it. `rollback_file` accepts a short commit id of at least 7 hex digits.

### Fixes

- update rust crate determinator to 0.13.0 (#2891)
- update dependency @assistant-ui/react-ag-ui to v0.1.11 (#2836)
- connect without waiting before the first attempt (#2918)
- update assistant-ui (#2937)
- resolve snapshot ids without refs, and teach an undo that applies (#2946)
- Fix the TUI leaving the cursor at the top-left of the restored screen on exit, which made the session breakdown and "Resume this session by running" messages overwrite the pre-TUI screen content. The cursor position is now captured before the alternate screen is entered and restored explicitly after leaving it, clearing from there down; when that position is unknown (non-TTY, unresponsive terminal) or the terminal was resized during the session, exit output starts on a fresh line below all prior content. The panic cleanup path also re-shows the cursor.
- `rollback_file` no longer deletes files a snapshot never recorded or moves the branch. It restores only the paths recorded in the target snapshot into the working tree, leaving unrelated tracked and untracked files, staged changes, HEAD and the index untouched, in both the file and bash tool servers. A destination that has been replaced by a symlink or directory, or would escape the repository, is refused before anything is written and reported as a recoverable tool error. The success message and tool descriptions now describe the returned id as a snapshot rather than a new commit, and the docs (local history guide, script tools, bash MCP server and both crate READMEs) explain the target-only restore, the empty-tree limitation and the reverse-diff undo for a single change.
- Improve TUI Markdown readability in the transcript and fullscreen `cid:` document viewer. Adjacent Markdown blocks (headings, paragraphs, lists, fenced code, block quotes, and tables) now render with a single blank separator row, nested and wrapped list items preserve hierarchy with hanging indentation, fenced code blocks preserve internal blank lines, and fullscreen `cid:` plan/document views add whitespace margins around the document with overflow scrollbar chrome placed outside the right margin.
- Honor a structured-result request when the MCP toolset adapter wraps a native tool's raw JSON: the result now carries the tool's JSON in `structuredContent` (with its compact form as text), so `-o json` through a stdio MCP bridge prints the tool's raw JSON, and Python `tools.*` calls match native output for object results. A serialized `CallToolResult` still passes through unchanged, and a caller that did not ask for a structured result keeps the pretty-text envelope.
- Timing notices now explain themselves. Each `[Runtime note] ⏱ v1` notice keeps its structured JSON receipt and timing fields unchanged, and adds self-contained guidance prose after them: it identifies the note as an automated harness update rather than a user message, explains what elapsed, deadline, remaining, and budget mean, and gives pacing guidance. Urgency reflects the run's current position from the receipt's cumulative milestone coverage rather than the exact trigger, so a threshold that fires late (a 90% warning at 99% elapsed) or coalesces with a periodic bucket still says "at least 90% used and 10% or less remains" with wrap-up instruction, and periodic notices after the 90% mark never revert to normal-pace wording. Runs without a deadline get elapsed-only context stating there is no deadline. The prose never claims in-flight tools are forcibly stopped at the deadline instant, matching actual behavior where an expired deadline ends the run with a result a retry cannot renew, and describes the update schedule as becoming due at intervals and thresholds and delivered at the next safe boundary between steps, with separately due updates combined into one note, rather than promising guaranteed wall-clock delivery. The compact one-line rendering in the CLI and TUI parses only the machine-readable fields segment, so display is unchanged for both new notices and legacy persisted ones without guidance; the raw line, shown in full in detail views and the Web UI, is now readable on its own.
- Add a stable machine-readable `error.code` of `agent_not_found` to the HTTP 404 body `harnx-serve` returns when an agent does not exist or access rules hide it from the caller. The status, message, and `invalid_request_error` type are unchanged, hidden and unknown agents still answer byte-identically so callers cannot enumerate agents, and no other error (including other 404s such as `session not found`) carries a `code`, so clients no longer have to match the English message text to tell an agent-level refusal from other failures. Internally the status and `code` travel in a typed error frame separate from the message text, so caller-controlled text — agent refs, cursor payloads, query keys — can never collide with an annotation or spoof a status or code.
- `grep_query` returns its whole search report as structured content to `bash` scripts: the default call, `-o text` and `-o json` all print one compact JSON line that pipes into `jq`, and Python calls such as `tools.grep_grep_query(query="...")` return a dict (the runtime prefixes the server name onto the tool). The tool listing declares `harnx:script_output` and `harnx:output_schema` covering both result shapes (hits with `results_by_repository`, and the no-results `results` array), so `help grep_grep_query` shows an `OUTPUT` section and a `FIELDS (-o json)` list. Direct model calls keep the same 2-space pretty-printed JSON, byte for byte, and errors keep their text form in every format. Both the MCP adapter (served by `--mcp-stdio` and `--mcp-http`) and the direct MCP handler honor the `harnx:structured_result` request `_meta` and list the same capability metadata. (issue #3000)
- harnx-mcp-server no longer loses the cancellation of an in-flight tool call when its stdio client disconnects: an aborted tool call now publishes its cancel before it returns, instead of leaving it to a background task that died when the process exited.
- `harnx-mcp-remote`'s native mode now forwards the structured-result request to the upstream server. A `tools/call` from a `bash` script's inner call (or any caller that asked for `harnx:structured_result`) carries `"harnx:structured_result": true` in the request `_meta`, so an upstream that supports it answers with script-style `structuredContent` — mapped stdout, stderr and exit status in BashKit, `-o json` output, and a `dict` from Python's `tools.NAME(...)`. Calls that did not ask keep model-style results: the capability is sent only when the caller requested it, and trace-context params still ride along beside it. This matches what `harnx-mcp-bridge` and the k8s sandbox already did.
- Opening a NATS connection no longer waits 200 ms before its first attempt, which every CLI command, completion lookup, MCP reservation and tool discovery paid on each fresh connection.
- Fix NATS worker turns that failed when a tool returned an image already stored in JetStream but not yet cached locally.
- A slow local `nats-server` startup no longer gets killed after 15 seconds. Waiting for the broker to report its port, accept connections, or recover its JetStream store is now unbounded while the process stays healthy: status notices appear on stderr after 5 seconds and every 10 seconds after that, and Ctrl-C stops the wait. Cancelling one waiting command no longer kills a broker startup that other callers still need — only exiting harnx itself stops and reaps the broker it owns. New commands, `--session` configuration, session listing, and tool routing wait for broker readiness outside their operation timeouts instead of failing through them, and a TUI whose initial history load failed repairs its transcript once the broker is back, without a restart.
- Fix `plans_get_*` and `plans_list_*` output in `bash` scripts. All output modes print JSON that can be piped to `jq`: a document for getters or an `{items, next_cursor}` page for list tools. Python calls return dictionaries, and `help` shows the available fields. Direct-call formatting and links are unchanged.
- Scripts can now `import re` in their embedded `python3`, and the script VM's memory limit is enforced through BashKit 0.21's metering allocator, which `harnx` and `harnx-worker` install.
- Session history and metadata tools now return JSON values in Bash scripts and Python run inside `bash`. In Bash, `-o json` now prints the payload instead of the MCP envelope. If a script reads `.content[0].text` in that mode, update it to use the payload directly. `help` lists the metadata fields. Direct calls still return JSON text. Text pipes also omit user-only inline media after attachment conversion.
- Worker activation now recovers sessions whose lease remains present past its TTL instead of parking indefinitely: alongside existing immediate CAS reclaim for a holder provably dead on the same host, activation preflight and claim now reclaim any lease whose age on the broker's `STREAM.INFO` clock is strictly past three effective TTLs (`max(claimant_ttl, observed_writer_ttl)`), which covers abandoned leases from foreign hosts and legacy headerless records. Generic lease acquisitions (GC and k8s elections) keep their prior behavior and never sample broker time. A headerless legacy record plans against the 30 s default TTL floor; a present `Nats-TTL` that is zero, `never`, overflowing, or not understood disables age reclaim for that lease; a broker response without usable time (`ts` missing/invalid or a clustered response naming no `cluster.leader`) keeps the holder protected. Worker activation also requires a positive whole-second TTL, anchors its confirmation deadline immediately before the successful create, and discards a create whose acknowledgement arrives after its TTL expires.
- A worker session that needs a tool server another session is still starting now waits for that start, instead of discovering tools before the server has registered and finding none of its tools.

## 0.35.1 (2026-11-24)

### Features

- file tools behave like shell commands in bash scripts (#2847)
- script tools' Bash bodies get the tools' shell forms (#2853)
- commands and fetches behave like shell commands in bash… (#2856)

#### Allow callers with `prompt` scope to create sessions with client-chosen IDs by sending a first prompt when access rules are enabled.

When access rules are enabled on `harnx-serve`, `POST /v1/agents/{agent}/sessions/{session}` no longer requires pre-allocating a session ID via `POST /v1/agents/{agent}/sessions` (which remains available for reserving server-generated short IDs). A caller with `prompt` scope now creates and claims a client-chosen ID on its first qualifying prompt: for JSON-RPC (`Content-Type: application/json`), a `session/prompt` with nonblank `text` or non-empty `attachment_refs` and no `resume` entries (attachment-only prompts still require a `text` field, which may be `""`); for SSE (`Accept: text/event-stream`), a valid AG-UI run input with no `resume` decisions whose last supported message (after dropping unknown roles) is a nonblank `user` message. The session ID must be a safe path segment with no leading or trailing whitespace and satisfy the runtime's `SessionRef` validation (`[A-Za-z0-9_-]+` of at least 6 characters, matching attachment uploads); IDs that fail (such as `demo` or `pr.12`) receive the same opaque guard HTTP `404` without claiming or falling back to a generated ID.

Callers without `prompt` scope (such as `admin`-only callers) receive HTTP `403 Forbidden` (`session creation requires prompt scope`) on a qualifying creating prompt to an unseen ID, with nothing created. Every other request on an unseen ID (non-prompt RPCs, blank or `resume`-bearing prompts, promptless or `resume`-bearing SSE runs, malformed requests, non-`POST` methods, deeper subroutes, existing orphan `SESSION_` streams without metadata, or a live local actor without canonical metadata) returns the same HTTP `404 Not Found` as an inaccessible session for refused (404) outcomes; this parity doesn't cover every partial-outage outcome. For `POST /v1/agents/{agent}/sessions/{session}` with a claimable ID and no deeper segments, both unseen and foreign-owned IDs reject a declared `Content-Length` over 20 MiB immediately with `404` before reading any body bytes, and otherwise share a bounded body read (20 MiB cap, 30-second deadline) returning `404` when over the cap or unfinished at the deadline. Proxies or ingresses in front of `harnx-serve` must allow at least 20 MiB bodies and a 30-second upload time for claim-candidate `POST`s. Pre-reservation attachment checks run before reservation: denials, malformed refs, or `>32` `cid:media` refs return the guard's HTTP `404`, and preflight broker outages return HTTP `503`, leaving the ID unclaimed. Broker outages during metadata reservation on unseen IDs also return HTTP `503` with the guard's JSON error body, not JSON-RPC `-32003` (including post-connect KV write timeouts, broken pipes, or no responders), without admitting the prompt, though a reservation outage after canonical KV creation committed can leave the ID claimed by the caller so a same-caller retry resolves as owned. Concurrent creators race atomically in NATS KV (`SessionMetadataStore::create`), with the winning record authorized against the caller.

Session deletion (`harnx delete session` and worker retention GC) now purges the canonical metadata key `sessions/<owner>/meta` last, after the transcript stream, lease, invocation journal, non-canonical metadata keys, interaction checkpoints, media, plans, and A2A state. A partial deletion keeps the old owner so other prompt-only users cannot claim the ID until deletion is re-run or collected by retention GC (note that retrying deletion rewrites the invocation journal's 1-hour tombstone, which refuses journaled tool calls on the reused ID for another hour without blocking the claim itself). If the canonical record's revision changed during deletion, the final purge is skipped instead of removing the newer record: the CLI prints `Incomplete deletion of remote session` (including `metadata_keys_deleted`) to stderr and exits `1`, and retention GC counts `skipped_metadata_changed` instead of `deleted`. Once fully deleted, anyone with `prompt` scope can reuse the ID.

**Upgrade order and operator notes:** On clusters that use access rules, upgrade every component that deletes sessions (`harnx` CLI, and `harnx-worker` instances running retention or orphan GC) and let any in-flight old cleanup runs finish **before** upgrading `harnx-serve` (there is no feature flag). Older deleters purge canonical metadata before media and plans and would leave claimable partial deletions. When rolling back, roll back `harnx-serve` **before** rolling back the deleters. Finish retrying `harnx delete session` on any sessions whose deletion failed before canonical-last ordering before enabling or upgrading to a `harnx-serve` with client-chosen claims, so leftover media or plans cannot be reached by a later claimant or deleted on a late retry.

#### Inside a `bash` script, `bash_exec`, command templates and the fetch tools now print like shell commands, and tools behind `harnx-mcp-bridge` or in the k8s sandbox get their shell forms too.

`bash_exec` and non-jsonl command templates print the command's stdout and stderr separately and exit with its status like `bash -c` (124 for its own timeout, 125 when it could not start, 130 when a new message stopped it). `bash_spawn`, `bash_wait`, `bash_status` and `bash_read_exec_log` report in the same style. The fetch tools print the page text with notes about cut-off output on stderr. Direct tool calls are unchanged apart from the signal status below.
A script tool's Bash body gets these forms too, so a failing `bash_exec` there ends the body under `set -e` unless it is guarded. `bash_read_exec_log` has a new `line_numbers` parameter. A command killed by a signal under the sandbox now reports 128 plus the signal number instead of 1, in direct calls too.

#### Make the file tools behave like shell commands inside `bash` scripts: `fs_read` prints plain file text like `cat`, `fs_ls`, `fs_find` and `fs_grep` print one entry, path or `path:line:text` row per line, notes about cut-off results go to stderr, and `fs_grep` exits 1 when nothing matched.

Tools declare their shell form with `ToolSpec::with_script_output`, and `fs_read` gains a `line_numbers` parameter (default on for direct calls, off in scripts). The shell form applies to natively registered tools only; the same tools reached through MCP (a bridge or the k8s sandbox gateway) keep the text form. Direct calls from a model are unchanged, except that `fs_grep` now searches a file when `path` names one instead of reporting no matches, and reports an error when the path it was given can't be read, is too large to search or is binary.
A tool command the script layer refuses now exits 126 instead of 3, 4 or 5, with a `needs approval:`, `blocked:` or `rejected:` message on stderr.

#### A script tool's Bash body now gets the same shell forms as a `bash` tool script.

In an existing body, `fs_read` prints the file's text like `cat` where it printed numbered lines, `fs_ls`, `fs_find` and `fs_grep` print plain lines, `fs_grep` exits 1 when nothing matches (under `set -e`, use it in `if`, with `||`, or add `|| true`), and `-o json` prints the tool's fields. Python bodies are unchanged.

### Fixes

- update dependency @radix-ui/react-dropdown-menu to v2.2.1 (#2884)
- update rust crate lru to 0.19 (#2892)
- give the claim continuation's run request its snapshot features (#2905)
- Fix attachment uploads failing when the NATS duplicate check errors but the object store can still accept writes.
- Limit each attachment download from the NATS stream leader to 30 seconds for all chunks and retries, instead of starting a fresh retry budget for each chunk.
- Web UI attachment uploads now reuse a per-cluster NATS connection and bucket handle instead of connecting and ensuring the `harnx_attachments` bucket on every request. The first upload to a cluster initializes the connection single-flight and later uploads share it, so repeat and concurrent uploads are faster and the broker sees one upload connection per cluster per `harnx-serve` process. A deleted object store is detected on the next upload's failure and re-ensured; a failed best-effort replica reconciliation is retried at a bounded rate instead of being re-attempted (or forgotten) on every upload.
- Web UI attachment uploads no longer leave behind the version a part wrote when the session turns out to be deleted or replaced while the upload is in flight. The upload captures the session's incarnation (`created_at`) from its metadata before the first stored part and rechecks it after every acknowledged object-store put, before the ref is returned. If the session is confirmed gone, or was recreated under the same id with a new incarnation, the upload answers 404 with no refs and removes only the object version the failed put itself wrote — never the whole owner/name, and a dedup hit purges nothing. Object versions committed for earlier parts of the same request remain (they are content-addressed and harmless). Known residual race, as documented on `purge_version_of_gone_session`: a concurrent upload of the same content can dedup-hit the just-written version between its commit and this purge, and the ref that upload returned can then point to removed data. A recheck that fails on transport keeps the F3 failure contract: 503/500 per the connection-state classification, and nothing is purged. Sessions that were never created (no metadata record) upload as before. With access rules enabled, the guard proves the session exists before the upload body is read; when the session's record is absent by the time the upload stores its first part (it was deleted between the guard and the store), the upload answers the same 404 instead of storing unrechecked, and rules-on uploads to an already-deleted session answer 404 before reading or storing anything.
- Web UI attachment upload failures now return a fixed, credential-free error message instead of echoing the internal failure chain (which included the NATS object-store key). The full chain stays in the server log, with credentials in common NATS URL forms (URL userinfo like `nats://user:pass@host`, and query-string tokens on both schemed and schemeless `host:port?token=...` addresses) masked before upload errors are logged. Upload-path failures that reach the upload error mapper with a recognized broker-unavailability cause return 503 "attachment object store is unavailable"; other store failures return 500 with the fixed, credential-free generic message. Unavailability is classified by typed error causes rather than message text — the JetStream API wrapper errors (no responders, cluster not available, stream offline, exhausted retry budget), a failed bucket ensure on a lost connection, a connection-state fallback for puts whose publish errors were stringified, and a failed dedup-probe read whose typed cause chains into a put that then lost its own. With access rules enabled, the same classification maps an unreachable metadata broker in the upload ownership guard to a 503 instead of the generic 400; the guard answer keeps the request-error envelope, so its message text varies with the failure, unlike the upload error mapper's fixed 503 body. A put whose old-chunk cleanup fails after the new version committed no longer fails the upload: the committed version is reported and rechecked like any other, but only when the re-read metadata is provably this put's own version, so a concurrent replacement or a deleted record fails the upload without purging anyone else's object, and the un-purged previous chunks become invisible orphans. Not covered: a put against a warm bucket whose JetStream stops answering mid-write without leaving a typed cause still returns 500.

#### Stop `history_snapshot` from returning assistant reasoning inline as a `<think>` block

Snapshot `content` now matches the answer text the live AG-UI stream sends. Reasoning comes back separately in a `history_reasoning` map, and SSE clients that send `x-harnx-snapshot-features: history-reasoning` also get a `history_reasoning` custom event after each snapshot. The web UI reads it to keep showing collapsed thinking after reloads and in archived history.

Upgrade note: web UI builds older than this release won't show thinking after a reload against a new server, and the web UI only sends the opt-in header to its own origin, so cross-origin deployments get answer-only snapshots in the main transcript.

#### Authorize `session/prompt` attachment refs against their source session owner when access rules are enabled.

With access rules on, a `cid:media` attachment ref supplied to the protected JSON-RPC prompt ingress is now checked against the session that uploaded it before the prompt is admitted: the caller must have the same access to that source session that the session routes require (matching owner, alias expansion, or admin scope on the source agent, normalized for the destination cluster). Previously any holder of a ref could attach private media to a prompt in a session they control, letting the destination model read content another user uploaded. Unauthorized or unattributed sources now fail closed with a generic `-32005` "attachment not found" JSON-RPC error before any log append, turn activation, or blob lookup; malformed refs keep their validation rejection. Same-session refs, a caller's own cross-session refs, admin callers, and rules-off bearer-CID behavior are unchanged.
Authorization now opens the session metadata bucket read-only once per prompt — no provisioning `ensure`, one broker connection per request instead of one per source, leader-backed reads preserved, and none at all for prompts without `cid:media` refs — and a prompt carrying more than 32 `cid:media` refs is rejected with `-32602` (HTTP 400) before any broker work. When the source session's metadata cannot be read because the broker is unavailable, the prompt fails closed with `-32003` (HTTP 503) "session metadata unavailable" instead of the generic 404, and the failure is logged server-side at `warn`, so an outage is no longer indistinguishable from a denial. Any other read failure — an absent record, an undecodable one — keeps the generic 404 denial.

## 0.35.0 (2026-11-23)

### Breaking Changes

#### Make header comma handling explicit for user identities and group/role memberships.

**Breaking:** `header:NAME` and bare `NAME` now treat each field as one opaque, trimmed value without splitting commas or unquoting. User identities retain the first repeated field; membership headers collect every repeated field. This preserves DNs such as `X-Amzn-Mtls-Clientcert-Subject: CN=alice,OU=eng,O=Acme Corp`, including RFC 2253 escaped commas.

Migrate group/role configurations that relied on comma-separated lists from `X-Groups` to `header-csv:X-Groups` (and similarly for roles). This applies to `serve_group_headers` / `serve_role_headers`, their environment variables, and both servers' `--group-header` / `--role-header` flags. To retain legacy first-comma-item user IDs, select `header-csv:NAME` in `--user-id-source` / `serve_user_id_sources` or A2A's `--user-id-header`.

`header-csv:` uses one shared list parser for identities and memberships. Double-quoted items can contain commas, so `"CN=admins,OU=eng,O=Acme", "CN=ops,O=Acme"` supplies two DN groups. Quoted `\"` and `\\` decode to quote and backslash; other escapes stay literal. Unquoted `\,` does not split and stays literal. Repeated membership fields are comma-joined before parsing. Malformed lists fail closed; user identities also reject an empty first item. Unsupported membership source kinds fail startup. Cookie, bearer, and forwarding-header behavior is unchanged.

#### Remove legacy NATS process-based hook system, including `harnx-hooks`, `harnx-hookset`, `harnx-hookset-server`, and `harnx-claude-compatible-hook-server` crates and binaries. Tool-intercepting hooks are replaced by in-process tool middleware, and lifecycle hooks are replaced by in-process lifecycle event hooks (`SessionStart`, `UserPromptSubmit`, `Stop`, `StopFailure`). The compatibility tool `harnx-claude-hook-tools` provides Claude hook protocol execution via trusted middleware.

Breaking: legacy `hooks:` command entries and the removed hook-server `--jaq` mode no longer load or run. Migrate tool policy to middleware and lifecycle commands to event-hook scripts. `harnx-sandbox-run` now accepts `--hook environment <COMMAND> [ARGS...] \;` with native MCP stdio environment tools; credential and proxy binaries no longer expose their temporary legacy JSONL adapters. Saved approvals from older sessions remain readable and answerable.

### Features

- stream live progress from JSONL tool templates (#2714)
- make script-mode tool commands pipeable (#2838)
- move shipped agents to GPT-6.2, Fable 5.2 and Gemini 4 (#2839)
- return image blocks and offload large tool images (#2844)
- Answer middleware A2UI forms through A2A with an `application/a2ui+json` DataPart or shared plain-text fallback. Build canonical input and action-context data through the shared response contract, show correctable validation errors without recording a decision, and preserve exact receipt binding and saved structured replies across replica recovery. Confirmations keep their yes/no text format.
- Answer middleware confirm interactions through A2A yes/no replies. Show one durable challenge at a time, bind retries to the exact request, and recover accepted replies across replicas. Unsupported interaction kinds allow denial only.
- Steering messages into a running A2A conversation now join its live turn and answer on the same task instead of failing with the busy error. A `SendMessage` or `SendStreamingMessage` for a context whose task is still running is delivered to that task's turn as new user input (injected at the next tool-round seam, or answered in a continuation round under the same invocation when the turn has no seam), returns the same task id, and streams on that task. Retries with the same `messageId` dedupe to the same task while it is live, without double delivery (a crash between appending the row and recording its mapping, followed by the task settling before the retry, is the documented at-least-once crash window and can re-answer on a new task); changed parts under the same id still fail the fingerprint check. Parked `INPUT_REQUIRED` tasks keep their dedicated reply path and busy error, and a fresh message after the previous task drained its steered continuation rounds no longer wedges the context. A steered continuation round that needs human approval parks the task as `INPUT_REQUIRED` on the same task, and approving it now resumes the drain: replies to such a challenge wake the owning worker, and an in-flight continuation round resumes with the steered row as its initiating user message.
- Define the shared response contract for A2UI `interact` surfaces: how bound inputs and action context map into `InteractionResponse.data`, one durable acceptance check validating action and data shape against the requested surface (new `invalid_response` outcome), and frontend-agnostic plain-text render/answer-parse helpers for A2A, ACP and CLI fallbacks. The serve `session/interaction_response` RPC now forwards any action and data to that check instead of rejecting non-confirm replies up front.
- Answer middleware A2UI interactions from ACP and the CLI. ACP renders pending A2UI surfaces with the shared plain-text fallback and offers one option per declared button action (inputs are answered with their declared defaults, since ACP permission replies carry only an option ID). The new `harnx interact list` and `harnx interact answer` commands show a session's pending interactions with their exact identity and submit answers — action, structured data, optional note — through the same durable acceptance path as the web and TUI frontends, reporting accepted, already-applied, stale, conflicting, and invalid outcomes without journaling invalid replies.
- Answer durable middleware confirmations through ACP permission requests, including after loading or resuming a session. Show one ready request at a time in manifest order, bind replies to the exact interaction and request sequence, and report rejected or stale responses to the client. Unsupported interaction kinds offer only Reject. ACP v1 permission replies have no free-form note field. Legacy HITL choices are unchanged.
- Add `patches` front-matter field to agents. The worker runs these jaq filters at session activation with the session creator's caller principals bound as `$user` (`user_id`, `users`, `groups`, `roles`), producing the effective agent configuration for tool declarations, script mode, and server demand. Caller principals are snapshotted at session creation and inherited by subagents and handoffs.
- Bash tool templates can declare `protocol: jsonl` to stream live progress to the TUI and Web UI, and `wait_for_pr_stable` uses it to keep the link to open or view the pull request on screen while it waits.
- Run Claude-protocol hooks from middleware with the new harnx-claude-hook-tools service, including input and response mutations, decisions, context, and persistent JSONL commands.
- Add long-lived tool service mode to `harnx-aws-creds` and `harnx-k8s-creds`, exposing `aws_creds` and `k8s_creds` toolsets with `aws_creds_environment` and `k8s_creds_environment` tools. Provide opt-in `credential-tools` example package with tool server configs and bash middleware. `harnx-sandbox-run` queries the environment tools over MCP stdio and keeps helper processes alive while the sandboxed command runs.
- Persist middleware confirmation checkpoints over NATS. Completed sibling calls and private execution observations survive confirmation waits and worker changes without rerunning completed tools. Interaction replies bind to an exact request sequence and accept only one decision; legacy tool approvals keep their existing protocol.
- Redefine `hooks:` as in-process lifecycle event hooks: a map of `SessionStart`, `UserPromptSubmit`, `Stop`, and `StopFailure` entries carrying inline Bash/Python scripts, with `add_context`, `block`, `rewrite_prompt`, and `resume` operations, `on_error` policies, per-event name/override/disable resolution across global, tool-server/package, and agent levels, and Stop resume bounded by `max_resume`. Legacy `command:` hook entries fail config load with migration guidance; use middleware for tool events. Hook-added context now reaches the next model call mid-turn and on NATS HA worker turns.
- Lifecycle event hooks can now declare an opt-in `tools:` allowlist to call tools from Bash and Python scripts. In Bash, allowlisted tools run as builtin commands with standard CLI flags; in Python, scripts call `call_tool(name, args)`. Tool middleware wraps hook tool calls, recoverable tool errors return to scripts as error results, and locally managed NATS workers automatically start tool servers needed only by hooks on session activation. Literal `tools:` selectors that collide with event-hook operations are rejected during config load. Shared tool-context setup is bounded by the longest timeout among tool-declaring hook entries. Configuration parsing rejects unknown fields; remove `tools:` from hook entries before downgrading to an earlier harnx version.
- Add strict `middleware` configuration in global config, tool-server files and agent front matter. Resolve named overrides and disables in order, load Bash/Python scripts relative to their declaring file or package, and version the effective chain for interaction resumption.
- Add Bash and Python middleware confirmation, accepted-answer lookup, and per-frame resume stashes. Confirmation requests stop the interpreter and return host-side checkpoints, including nested frames and saved result snapshots. Explicit step keys preserve interaction identity when reruns skip calls; restored envelopes keep their media and private metadata. Inner script calls fail closed on confirmation, and operator root calls auto-approve. Durable persistence and frontend response handling require the interaction driver.
- Add GET-only `fetch` to Bash and Python middleware scripts, scoped to each entry's `fetch:` host allowlist. Requests have a 10-second deadline and 256 KiB UTF-8 response limit; redirects and ambient proxies are disabled. Keep BashKit's `http`, `curl` and `wget` unavailable.
- Run configured Bash and Python tool middleware inside workers, including unmanaged workers. Scripts can rewrite inputs and results, deny calls, invoke allowlisted tools, and select downstream media through scoped result refs. Timeouts and cancellation stop scripts without implicitly repeating tool calls whose outcome is unknown.
- MCP tools join the same input_required flow as native tools. Bridged MCP servers that speak the 2026-07-28 protocol revision (MRTR, SEP-2322) can suspend a `tools/call` with `inputRequests` and `requestState`; the bridge maps the single elicitation request onto the native challenge path (confirm, or the documented A2UI subset: string properties become text fields, enums become choice pickers), and re-calls with `inputResponses` plus the echoed `requestState` beside the unchanged arguments. Sampling, roots, URL elicitation, multi-request and malformed results fail with a clear error, never a silent success. Harnx tool servers exported over MCP return a real `input_required` response instead of the compatibility error, and answers arrive through `ToolInvocationContext` unchanged. The MRTR capability is server-level: tools of a server that negotiated the revision are stamped `harnx:input_required`; older peers keep working over the legacy `initialize` handshake. A looping tool is cut off after 10 challenge rounds with a visible error result.
- Add OAuth acquisition and automatic refresh to native-mode `harnx-mcp-remote`, with dynamic registration or pre-registered clients. Ship `harnx-credentials-keygen` to generate key files for encrypted tool credentials. Encrypt durable browser-flow state and rotated tokens, coordinate refresh across instances, and keep user tool registrations valid after refresh. Guard OAuth HTTP requests against private-address access and redirects, and keep provider secrets out of tool results, NATS traffic, journals and logs.
- Non-modal A2UI surfaces, frontend half. The TUI shows every published surface inline with the transcript as a focused-Enter row ("▣ surface: … · Enter to act"), non-blocking: the composer keeps working and several surfaces can be outstanding at once. Enter opens an action form that reuses the shared A2UI widgets (T4.2), submits through the same durable path as every other frontend (`NatsSession::submit_surface_action`), shows the outcome (rejections keep the form open with the reason), and renders resolved surfaces as answered after reload/reattach — history rebuild and live observation both derive from the durable log. The new `harnx surface list` command renders published surfaces as text with exact identity and first-wins resolution; `harnx surface act` submits a declared button action with `--data KEY=VALUE`/`--data-json` input values built through the shared response contract, analogous to `harnx interact answer`.
- Add long-lived tool service mode to `harnx-proxy-auth`, exposing the `proxy_auth` toolset with the `proxy_auth_environment` tool. `harnx-sandbox-run` queries the environment tool over MCP stdio and keeps the helper process alive while the sandboxed command runs.
- Define custom agent-facing script tools backed by in-process BashKit Bash or Monty Python scripts that can call other allowlisted tools. Script tools can be defined globally in `config.yaml` (`script_tools:`) and in packages (`packages/<pkg>/script_tools/*.yaml`, one definition per file). Each definition specifies a name, description, JSON Schema `parameters` (with required top-level `type: object`), an opt-in `tools:` allowlist, an inline `bash` or `python` script body, an optional timeout (default 300s), and an output mode (`text` or `json`). Validated arguments are available via the `tool_input` command (Bash) or `tool_input()` function (Python). In Bash, allowlisted tools run as commands with standard CLI flags and exit codes; in Python, scripts call `call_tool(name, args)`. Script tools are exposed to models through standard `use_tools` selectors (literal names, globs, toolsets) and can be called from `bash` script mode via `bash_tools`. Inner calls pass through agent middleware, cannot prompt for interactive approval, and cannot call `bash`, control tools, or other script tools. Base-tool name collisions keep the original tool and disable the script tool with a warning. Locally managed workers start tool servers required by selected script tools automatically. Definitions are read at startup: adding or changing them takes effect after a config reload or restart. Older binaries ignore the `script_tools:` key and package `script_tools/` directories, so a downgrade leaves definitions unread and the tools simply absent rather than erroring. When package directories resolve to the same canonical path (for example, through symlink aliases), Harnx loads tool servers, clients, and script tools only from the first name in sorted order and skips aliases with a warning.
- Start tool servers declared by active middleware helper tools on local worker session activation. When the worker daemon manages tool servers locally, `configured_worker_services` selects servers matching `tools:` selectors across global middleware, enabled tool-server files, and agent front matter. Helper servers start without listing them in the agent's `use_tools`, are reference-counted, and linger across turns.
- Advertise direct child approval and middleware confirmation requests in sub-agent tool results and live progress, with exact request identities. Synchronous `session_prompt` now returns a non-error blocked handle so callers can continue with `session_wait` after the user answers.
- Native tools can suspend their own call asking the user for input. A `Toolset` declares `harnx:input_required` on its spec (`ToolSpec::with_input_required`) and returns `ToolInvokeError::InputRequired` (confirm or A2UI form, with an opaque bounded `request_state`) from `invoke_with_context`. The challenge travels the tool wire beside the arguments (`ToolReply::input_required`, MRTR SEP-2322 shape; older callers see a visible compatibility error), and the runtime converts it into the same durable interaction middleware interactions use, with an infrastructure-derived `tool:<server>/<tool>` producer and the tool's own request key. Answers and the latest state reach the tool on the rerun through `ToolInvocationContext::input_responses`/`request_state`, beside the arguments, surviving worker moves via the checkpoint store; repeated challenges each get their own prompt and only the latest responses.
- Render pending A2UI interaction requests as modal forms in the TUI, supporting the pinned Basic Catalog subset (Text, Button, ChoicePicker, TextField, Card, Column). Operators can edit inputs and select choices to build canonical response data, submit actions or deny dismissal with optional notes, and view/correct server acceptance rejections without losing in-flight form entries.
- Answer middleware confirmation requests in the TUI during local turns or when attached to a NATS session. Approve or deny one request at a time with an optional durable note, and see rejected or stale responses. Unsupported interaction kinds can only be denied. Legacy hook confirmation behavior is unchanged.
- Agent prompt templates can read the session creator's `__user__` snapshot (`user_id`, `users`, `groups`, and `roles`) to tailor instructions. Anonymous rendering supplies null `user_id` and empty lists, and agent or session variables cannot override the snapshot.
- Render pending A2UI interaction requests as modal forms in the web client, supporting the pinned Basic Catalog subset (Text, Button, ChoicePicker, TextField, Card, Column). Operators can edit inputs and select choices to build canonical response data, submit actions or deny dismissal with optional notes, and view/correct server acceptance rejections without losing in-flight form entries.
- Show durable middleware confirmations in the web client with Approve, Deny and optional notes. Add a session interaction-response RPC with exact request identity, idempotent retries and visible rejection errors while keeping legacy tool approvals unchanged.
- Render non-modal A2UI surfaces inline alongside chat in the web UI. Surfaces attach to their originating tool-call card or render directly in the thread without blocking the composer or conversation flow. Operators can interact with form components, edit inputs, and submit declared button actions with optional notes mapped to `user_message` via `session/surface_action`. Includes cyclic, depth-bounded (depth 64 aligned with core), and expansion-budgeted (4096 visits) component graph protection, surface error boundary isolation, per-surface scoped DOM identifiers, theme-aware tokens, human-readable rejection messages, and form locking on conflicting resolutions.

#### Return MCP image blocks from `harnx-fetch-tools` (`fetch_html`, `fetch_markdown`, `fetch_txt`, `fetch_json`, `fetch_readable`) for PNG, JPEG, GIF, and WebP responses up to 5 MiB. Unsupported image formats (such as SVG and AVIF) and images over 5 MiB return clear errors, while existing SSRF protections and `fetch_youtube_transcript` behavior remain unchanged.

When a successful native NATS tool reply exceeds the completion budget because of inline images, the toolset server now stores those images as session-owned `cid:media:` attachments and replaces them with `resource_link` blocks so the model still receives them. This covers `fs_read`, `fetch_*`, `attachment_read`, and the Kubernetes sandbox gateway.

Also allow `erato` in `pantheon` to call `fetch_fetch_markdown` for public image URLs without a sandbox, and update the `pantheon` and `coding` fetch tool configs and READMEs for image support.

#### Non-modal A2UI surfaces, backend half. Completed tool results may carry user-audience A2UI parts (`application/a2ui+json` embedded resources annotated `audience: ["user"]` for MCP tools, `user_surfaces` on native tool results): they are validated with the shared subset checks, persisted durably, published to frontends through new AG-UI `a2ui_surface` snapshot events, and stripped from model input. Frontends submit actions through the new `session/surface_action` RPC (and serve control path), which validates the action against the surface's declared generation and button, then routes it: `harnx.visibility` `invisible` records the action only, `note` (the default for direct tool actions) passes the action's user message to the model at its next call without starting a turn, and `turn` starts or joins a turn. An action may declare a direct tool target, executed through the operator tool RPC path with the session's effective tool permissions and middleware — no synthetic model tool calls.

Rollout warning: Actions write the new durable log variant `SessionLogEntry::SurfaceAction`. The writers are `harnx surface act`, the TUI surface action modal, the `harnx-serve` `session/surface_action` JSON-RPC method, and the worker control path. Transcripts containing new variants hard-reject on older binaries. Upgrade all cluster readers (`harnx-serve`, workers, `harnx-a2a-server`, ACP, TUI, CLI) before producers write any `SurfaceAction` entries. Rollback below this release is one-way once any `SurfaceAction` exists in a transcript.

#### `session_wait` and `session_send` with `wait` now return the child's final reply instead of a page of its transcript.

A settled prompt's result carries the child's last reply as `response`, thinking stripped, the same text `session_prompt` returns, and a failed turn's error as `failure`. A reply too long for the 128 KiB result is cut short and marked `response_truncated: true`. Before, both tools returned up to 128 KiB of the turn read forward from the prompt, so a long child's reply was cut off and every repeated wait on a running child returned the same oldest events.

A wait that ends while the child is still running returns `activity` instead: the child's tool call count, token usage and title, and its latest tool step (the start of its narration and up to four calls with trimmed arguments). `include_partial: false` leaves it out.

The `read` option is removed from both wait tools; use `session_load` with `prompt_id` to read a prompt's transcript. Pantheon's delegation guidance describes the new result fields.

### Fixes

- update rust crate a2a_server_lf to v0.5.3 (#2579)
- have Clio rebase before it squashes (#2731)
- update assistant-ui (#2745)
- update dependency @assistant-ui/react-markdown to v0.14.26 (#2749)
- update dependency @ag-ui/client to v1.0.4 (#2748)
- return the final reply from sub-agent waits, not a transcript page (#2806)
- update assistant-ui (#2822)
- update dependency @ag-ui/client to v1.0.5 (#2824)
- Keep user-only A2UI resources out of model output when a sibling surface is invalid. Reject cyclic, overly deep, or excessively expanded component graphs, and safely truncate old invalid graphs in text output. Redact obscured text-field defaults and resolve data-model-bound text and input labels in the text fallback.
- Show direct-child pending approval messages in terminal progress. In the TUI, press `a` on a child row or its detail view to answer legacy approvals or confirmation interactions using the child's exact request identity. Child confirmations wait behind foreground modals, report stale or conflicting answers, and leave the parent running. Non-interactive CLI progress displays awaiting state and messages without offering answers.
- Answer direct-child approvals from parent rows in the web UI. Legacy approvals use a new exact-generation RPC, so an old row can't answer a newer request that reuses the same tool-call ID. Confirmation interactions use the child's interaction-response endpoint. Rows show recorded answers for conflicts and link to the child session when a request or server can't be answered from the parent page.
- Fix sessions staying parked after clearing or resetting a suspended middleware round. New prompts no longer recover cleared tool calls or handoffs, and old confirmation replies cannot authorize them. Private checkpoints remain inert until session deletion; clearing doesn't undo side effects that already happened.
- Render `<agent>_session_send`, `session_load` and `session_cancel` results as one-line summaries in the TUI and CLI instead of a YAML dump. A dispatch-only send shows `dispatched <session_id>` (plus `(unconfirmed)` when the activation publication failed), a send with a wait shows the same status line as `session_wait`, load shows the prompt status, event count and a continuation hint, and cancel names the outcome. The model-facing results and the transcript detail view keep the full output.
- Keep delegates dispatched with `session_send` running after parent cancellation or failure, including cancellation during inline waits and server restart recovery. Cancelling `session_send` or `session_wait` stops observation only; explicit `session_cancel` and inherited run deadlines still stop the child. Synchronous `session_prompt` and `session_new` cancellation behavior is unchanged. Only work admitted after the upgrade is detached, and the guarantee needs every worker on the new version: an older worker that resumes a detached child after its parent stopped still cancels it.
- Claude Fable 5.2 answers HTTP 400 to a request that identifies itself as a Claude Code release older than 2.1.290. If your own `claude` client config sends Claude Code's `user-agent` and `x-anthropic-billing-header`, raise the version in both before selecting `claude-fable-5-2`; clients that use `CLAUDE_API_KEY`, including the ones the packages ship, are unaffected.
- `info session` now renders sessions when their agent or model configuration is unavailable locally.
- Accept durable interaction records in session-log readers and preserve completed tool results when another call suspends or fails. Park interaction-owned rounds and uncommitted selected handoffs during worker and A2A recovery instead of replaying tools or cancelling pending invocations. Checkpoint-store read failures also park work unless the bucket or key is confirmed missing. Durable interaction entries (such as `ToolCallCompleted` and `InteractionRequested`) are written to session logs whenever a tool round runs with a non-empty `middleware:` chain, including Daedalus handoff turns when the updated pantheon package is installed.
- harnx-mcp-remote now connects upstream on the first request when clients skip initialize, so harnx-mcp-bridge can wrap it. Concurrent requests share one connection attempt, failed attempts can retry, and shutdown cancels stalled handshakes.
- Recover interrupted middleware rounds from durable attempts and effective results without rerunning completed siblings. Uncertain downstream effects return an interrupted error instead of redispatching. Checkpoint-store failures leave the round pending until recovery can read its records.
- Persist trusted handoff selections with completed tool rounds and recover handoffs after worker crashes without calling the model again. Retries reuse the target session and prompt, and write one handoff commit per round. Middleware denials, error results and switch-shaped JSON without a result reference can't activate a handoff.
- Avoid describing missing required variables or middleware validation errors on agents without patches as errors that occurred after `patches`.
- Avoid reloading session history on new NATS tool rounds with no middleware. Probe the log tail and checkpoint ownership instead, while preserving durable recovery after middleware removal.
- ID-less `sandbox_connect` replaces a bound sandbox only when its claim is proven absent; a newly created claim with another activation failure is bound so the next connect can resume it. That delayed bind is conditional: it applies only while the session's stored binding is still the one the connect saw when it started, so a slow or cancelled connect cannot overwrite a binding a concurrent connect wrote — instead its untracked claim is destroyed after re-checking the binding (and, when the bind write's commit status is unknown, left to the claim's TTL). Use `sandbox_release` with `destroy: true` or connect with an explicit `sandbox_id` to leave a sandbox that never becomes usable.
- Script mode: optional tool flags take plain values, tool commands no longer print user-facing summary lines, and the `bash` result reaches the model once instead of twice. `harnx call bash` now prints the script's stdout and stderr and exits with its status, like `bash -c`; pass `--json` for the full result.
- Move Daedalus's Atlas handoff and the tool-confirmation demo from legacy hook approvals to durable in-process middleware confirmations. Document frontend answers, save/restore, crash recovery and safe cluster rollout.
- Surface-action rejection messages in the CLI, TUI and web UI now say when a direct tool may already have run and tell users to check session state before retrying. The CLI keeps a defensive message for a `pending` outcome, though the current submit API handles pending acknowledgements internally.
- Surface action submissions no longer fail with a spurious `lease_lost` while the action proceeds. A stale worker (paused or reconnecting) that lost the session lease used to answer resends with `lease_lost` before acknowledging; that reply could land after the real lease holder's `Pending` acknowledgement and become the client's terminal outcome, reporting failure for an action that ran. A worker that cannot prove lease ownership now refuses without a wire reply, so only a worker that proved ownership when it acknowledged can report `lease_lost`. Clients still get a definite answer: from the holder, or — when no holder answers at all — from the lease-checked idle fallback after the recovery budget.
- Compaction summaries no longer report an agent's instructions to its delegates as the user's own requests. The summarizer now receives the transcript as speaker-tagged elements (`<user>`, `<assistant>`, `<tool_call>`, `<tool_result>`, `<runtime_note>`) instead of headings, our own tag names inside message text are escaped, and a `<kept_after_summary>` block shows which messages, including the user's latest prompt, are replayed verbatim after the summary. The packaged compaction prompts and the built-in summarizer prompt explain the tags.
- Web UI attachment uploads are now written to the shared NATS `harnx_attachments` object store before the upload response returns, so a prompt that references the uploaded file is admitted by any replica (or the same pod after a restart) instead of failing with HTTP 409 because the blob only existed in the receiving pod's local attachments directory. The local file is kept as a warm cache. If the object-store write fails, the upload now returns an explicit 5xx (503 when the broker is unreachable, 500 for other store failures) with no attachment refs, instead of silently returning a ref that other replicas cannot resolve; malformed, oversized, or unsupported-type parts keep their existing 4xx responses.
- Reduce stack use when dispatching TUI commands, fixing a Windows stack overflow when confirming transcript deletion.

#### Log completed A2A requests on `harnx_a2a_server::requests` with export, method, protocol IDs, state or error, and duration. Streaming records include event counts and end reasons, including disconnect and shutdown. Caller identities appear only at debug level; message content and tokens aren't logged.

Honor `HARNX_LOG_LEVEL`, `HARNX_LOG_FILTER`, and `HARNX_LOG_FORMAT` while keeping tracing fields structured. Migrate directive-style `RUST_LOG=harnx_a2a_server=debug` to `HARNX_LOG_LEVEL=debug HARNX_LOG_FILTER=harnx_a2a_server`; only bare levels in `RUST_LOG` remain a fallback. Tracing output now goes to stderr instead of stdout.

Load `.env` before parsing CLI arguments, matching `harnx`, `harnx-worker`, and `harnx-serve`, so its settings can supply CLI environment defaults and logging configuration. Backend abort now closes open SSE streams during shutdown; clients can reconnect after restart even when a stream ended without a terminal event.

#### Move the shipped agents to GPT-6.2 Astra and Sol, Claude Fable 5.2 and the Gemini 4 Carbon, Neon and Hydrogen models.

Oracle and Plato use GPT-6.2 Astra at maximum effort, then Fable 5.2 and Gemini 4 Carbon. Every Sol 6.1 slot becomes Sol 6.2 at the same price. Gemini 3.8 Flash slots become Gemini 4 Hydrogen, which costs twice 3.8 Flash's introductory price until December 31, 2026 and the same afterwards. The other Gemini 4 Argon slots, including Minos, become Gemini 4 Neon.

The model catalog adds `:high` and `:max` aliases for `gpt-6.2-astra` and `gpt-6.2-sol` and drops their sampling parameters. Gemini 4 Carbon, Neon and Hydrogen now reserve one request's 65,536 output tokens inside their shared 1,048,576-token window instead of listing the whole window as the output limit.

## 0.34.22 (2026-11-16)

### Fixes

- prefer bounded waits to preserve prompt caches (#2710)
- derive Claude thinking aliases and models from LiteLLM (#2709)
- drop models when all of a provider's entries are dead (#2711)
- `harnx-a2a-server` bearer verification now accepts JWKS keys whose RSA `n` or `e` is padded with `=`. Forge publishes its keys this way, so every Forge Invocation Token was rejected with `jwks key is invalid` (#2712).

#### Claude thinking aliases now match what each model accepts, and the model catalog drops models LiteLLM no longer lists.

- `:thinking` on Claude models that only accept adaptive thinking (Opus 4.7 and later and every 5.x model, on the Claude API, Vertex AI and Bedrock) sent a fixed `budget_tokens`, which those models reject. It now requests adaptive thinking, and their base models ask for readable thinking summaries.
- These models gain `:xhigh` and `:max` aliases on the Claude API and Vertex AI where supported, Opus 4.7 and later gain a `:thinking` alias, and Claude Fable 5.2 and Mythos 5.2 are added.
- Base models and `:thinking` no longer pin an effort level, so each model runs at its own default.
- Claude 3.x models no longer get a `:thinking` alias they can't use.
- Models LiteLLM stops listing or marks deprecated are removed, such as `claude-opus-4-1`, `gpt-3.5-turbo`, `o1`, `o3-mini` and `deepseek-chat`.
- xAI and Z.ai models, rerankers and Cohere's chat models are now refreshed from LiteLLM too, which adds current Grok and GLM models and updates Grok 4.20's prices.
- Models harnx's client can't call are no longer listed: Vertex AI's partner models such as Llama, gpt-oss and Grok, Vertex multimodal embeddings, and Bedrock rerankers.

## 0.34.21 (2026-11-15)

### Features

- have Pantheon reviewers read before executing (#2656)
- route reviews by file kind and audit dependencies (#2660)
- compress the tool invocation journal bucket with S2 (#2666)
- expire deleted-session tombstones and standalone rows (#2668)
- collect read-only sessions and orphan streams that hold messages (#2671)
- cap agent waits at 240 seconds and end them early on new messages (#2677)
- let agent callers join a busy child session's active turn (#2694)
- Add opt-in health/readiness checks to `harnx-a2a-server` with `--healthz-addr` or `HARNX_HEALTHZ_ADDR`. Readiness becomes healthy after bootstrap and the A2A listener bind, then returns to 503 before runner shutdown on SIGTERM or Ctrl-C. Add bounded-route HTTP request metrics to the existing `--metrics-addr` Prometheus listener and document separate application, readiness and metrics ports for Kubernetes deployments.
- Add base64 encoding support to `attachment_create` for binary attachments, with encoded-length and decoded-size checks. Require UTF-8 decoded bytes for text MIME types so created attachments remain readable. Document the broker request limit separately from the 5 MiB handler ceiling. Show a schema-gated PNG creation idiom in the script-mode `bash` description using the agent-visible tool name, including server and package prefixes.
- Sessions that are only read now expire, and orphan session streams are deleted even when they hold messages. Reading an attachment or plan (`cid:` links, `attachment_read`, `get_plan`, `list_plans` and the task and note reads) no longer refreshes the owning session's activity record; turns and attachment and plan writes still do, so session GC (`cleanup_remote_sessions_days`) deletes a session that is only read once the retention window has passed since its last turn or write. A `SESSION_` stream with no session metadata, such as one a lost or recreated `harnx_sessions` bucket left behind, is deleted once nothing has written to it for the retention window, whether or not it holds messages, unless a session lease, a scoped A2A lease or an unresolved A2A task holds the session. Each such deletion also removes the session's leftover journal rows, metadata keys, attachments and plans. At most 100 are deleted per hourly pass, so a backlog drains at about 100 an hour. `harnx delete orphan-streams` applies the same rule, and its default `--max` is 100.
- Collect orphaned `SESSION_` JetStream streams that have no session metadata (GH #2650). The hourly session GC previously enumerated only KV metadata, so a stream whose metadata write never landed was never collected. Each pass now inventories `SESSION_` streams, maps them back to a storage key through the stream subject (verified against the stream-name hash), and deletes an orphan once nothing has written to it for the retention window, unless a session or A2A lease or an unresolved A2A task holds it, after re-checking each of those and the stream's age immediately before the delete. Unmappable streams are reported and never touched, and deletions are bounded per pass. `harnx list orphan-streams --cluster <cluster>` reports the inventory as a dry run, and `harnx delete orphan-streams --cluster <cluster>` runs the same guarded cleanup on demand (holding the session-GC leader lease, so it cannot race the periodic pass; `--grace-hours 0` and a zero retention are never treated as a zero-hour grace window). Orphan reconciliation runs automatically wherever `cleanup_remote_sessions_days` is positive, reusing that retention window.
- Let parents send messages to running children with `session_send` or `session_prompt`. The message joins the child's current turn and wakes waits that stop on new messages. Joined messages keep the turn's existing deadline; `timeout_secs` doesn't extend it. Parents can use the returned `session_send` handle to wait for the response to their message. Waiting is namespace-wide: `session_wait` and prompt-scoped `session_load` accept any caller in the agent namespace, not only the parent that dispatched the prompt.
- Allow bash command templates to opt in to new-message interruption with `on_user_message: terminate`. Interrupted templates terminate their process group and return partial output with `stopped_by: new_message`. Enable this for Pantheon's PR stability waiter so agents can read new messages before restarting the wait.

#### Add durable `session_send` and prompt-specific `session_wait` tools for asynchronous sub-agent work. Extend `session_load` with bounded paging, filters, and continuation metadata.

`session_load` now returns a bounded page by default instead of the legacy unbounded event array. Consumers that need more history should follow `next_index` or use `read.entry_index` with `read.byte_offset` to retrieve omitted content. The response retains `session_id` and `events`; event payloads use the shared rendered, source-indexed format.

#### Add optional nested `wait` configuration to `bash_spawn` with duration and output-filtering controls, preserving process lifecycle on wait expiry and updating eligible agent guidance.

- `bash_spawn` accepts an optional nested `wait` object with `head_lines`, `tail_lines`, `max_output_bytes`, and `grep`.
- Omitting `wait` preserves immediate spawn behavior. Wait expiry returns partial output without terminating the running process. The wait's duration fields are described in the bounded soft waits release note.
- Shipped `coding` and `pantheon` agents with the full shell execution trio (`bash_spawn`, `bash_wait`, `bash_terminate`) now prefer `bash_spawn` with nested `wait` for tests, linters, and builds, with `bash_wait` or `bash_terminate` for post-expiry management. `bash_exec` remains available for quick synchronous commands.
- MCP tool listings now carry each tool's request-timeout policy in `_meta` (`timeout_secs`): `harnx-mcp-bridge` copies it into `ToolSpec.timeout_secs` for its NATS registration, and `harnx_toolset_server`'s MCP adapter writes it from native specs. Bash `spawn`/`wait`/`exec` advertise `0` (no elapsed deadline) on this route, matching the native NATS toolset, so a bridged nested spawn wait returns its first execution_id-bearing response instead of expiring at the caller's 60-second request backstop. Third-party MCP servers that advertise nothing keep the caller's default backstop; malformed values are ignored rather than disabling a deadline. Direct stdio clients are unaffected.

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

#### Derive caller identity from Atlassian Forge Invocation Tokens and bearer JWT claims in `harnx-a2a-server`.

Configuration has two parts:
1. Bearer identity sources (`forge-fit`, `bearer-claim:CLAIM` via `--user-id-header`) read caller identity from the `Authorization: Bearer` token.
   - For `forge-fit`: user calls format as `CN=<principal>,OU=<context.cloudId>,O=atlassian.com`; automation and anonymous calls format as `OU=<context.cloudId>,O=atlassian.com`.
   - For `bearer-claim:CLAIM`: uses the named top-level string claim from the token.
2. Built-in JWKS verification (`--bearer-jwks-url`, `--bearer-issuer`, `--bearer-audience`) verifies RS256 token signatures against remote keys with 10-second clock-skew leeway, requires `exp`, checks `nbf`/`iat`, and caches keys for at most 10 minutes after a successful fetch. An unknown `kid` or an expired cache triggers a single-flight refetch, throttled to one attempt per 30 seconds even after failure or cancellation. Expired keys fail closed if refresh fails, with no stale-key grace period, so an outage can't extend trust in removed keys.

Built-in verification is recommended. When verification flags are omitted, bearer sources operate in decode-only mode, safe only behind a reverse proxy that verifies tokens before forwarding requests. AWS ALB rejects a `jwt-validation` listener configuration whose issuer isn't a URL, so it can't be configured for the FIT issuer `forge/invocation-token`; use the server's built-in verification for Forge deployments. To require a valid token, configure the bearer source as the only `--user-id-header` source plus verification flags. Present bearer tokens that fail decoding or verification fail closed with HTTP 401 / JSON-RPC -32000 and do not fall through to later sources; requests lacking an `Authorization` header fall through to later sources.

#### Raise default tool-output truncation to 128 KiB and 1000 lines and stop clipping long lines by default.

- Use a shared default of 131,072 bytes and a 250-head/750-tail line window for fs read, grep, bash tools, templates, the bash script tool, fetch, attachment text reads, and MCP bridge previews. Long lines are no longer clipped per line by default.
- Keep TUI and CLI display truncation unchanged.
- Set sub-agent `session_load` and `session_wait` defaults to 131,072 bytes and 250/750 lines per event; raise their byte ceiling to 307,200.
- Set attachment text `byte_limit` default to 128 KiB.
- Set MCP bridge default result size to 131,072 bytes; `--max-result-bytes` and `HARNX_MCP_MAX_RESULT_BYTES` still override it.
- Set fetch `max_length` default to 131,072 characters.

#### Add `harnx call bash '<script>'` CLI subcommand and `.call bash <script>` TUI dot-command to run ad-hoc BashKit scripts directly without triggering an LLM inference turn.

Scripts run in an isolated subshell with an in-process virtual filesystem (`/tmp`), no host filesystem or network access, and exposed inner tools mapped to shell commands. For agentless CLI invocations, Harnx uses bounded static AST analysis to infer literal tool command names and claim backing servers; providing explicit `--tools` selectors disables inference and supports additive selection alongside named agent configurations. The TUI dot-command executes against the active session's effective tool selection without flags or inference turns.

Operator-initiated scripts run under scoped operator consent: inner tool calls that trigger `PreToolUse` confirmation hooks (`ask`) auto-approve, while normal agent Bash scripts continue to fail closed with exit code 3. Hook `deny` decisions strictly block inner calls, control tools remain excluded, and child sessions spawned by inner tools retain their normal confirmation policies. Nonzero script status reports execution failure with CLI process exit code 1 while preserving the script exit status in the tool result payload.

Named agent CLI invocations and TUI `.call bash` execute on the tool worker, so workers must be upgraded and restarted together with the frontend; a worker built before this feature rejects the Bash command with a clean error. Agentless CLI invocations run in-process.

#### Read attachment bytes from script-mode bash through a read-only `/attachments` mount.

Use `/attachments/<full-media-cid>` without another URL-encoding layer. Reads are lazy and cached per invocation, with 10 MB per-file and 100 MB cache limits. Listings remain empty, mutations fail with a read-only error, and oversized blobs fail instead of returning truncated bytes. Runtime reads use the round's broker connection and match `attachment_read` access rules, including explicit cross-session CID references.

Externalize inline inner-tool images, audio and embedded resources before scripts receive results, including JSON output, structured content and partial results. Return attachment markers with readable `/attachments` paths in place of inline media blocks (data URIs inside plain text are left alone). Reads from `/attachments` follow `attachment_read`'s access rule but don't pass through tool selection or `PreToolUse` hooks. Uploads use the parent agent/session identity and finish before the command returns; storage failures stop the script rather than exposing inline data.

#### Enable embedded Monty Python in script mode. `python3` and `python` can process

virtual `/tmp` files and read `/attachments`, without host filesystem, network,
or tool-call access. Apply per-run Python memory and time limits, and stop busy
loops on cancellation without blocking the agent executor.

Known risks: Python memory limits (64 MiB) and run timeouts (86,400 seconds by
default, 1 second in the test harness) are cooperative VM limits, not hard process
isolation. Under BashKit 0.20.2 / Monty 0.0.19, certain inputs can
crash or OOM the entire host worker process. Known failure examples include:
`json.dumps(0, indent=10**9)` aborts with SIGABRT (~159 MiB at indent 134217728),
returning deeply shared list graphs (`x=[x,x]` ×30) expands to ~500 MiB during export
ignoring timeouts, `pass; import re` bypasses the import gate (~302 MiB via `re.split`),
parser recursion on long expression chains, and untracked native allocations in
`str`/`bytes` `join`/`split`. A shared work budget also caps scripts at ~95 Python calls.
Python cannot be disabled separately in this version. Use script mode with Python only
where a crashed worker is acceptable, or leave `bash_tools` unset for untrusted prompts.

#### Report a turn whose worker is gone as `stalled` in `session/get`, on every replica.

`session/get` used to report `running` forever for a durable prompt no worker ever claimed, or after the worker's lease disappeared, and a replica whose follow had just failed cached `idle` beside a stale `last_turn`. The state is now derived on each read from the log and the lease sample, the same way on every replica:

- `{ "status": "stalled", "reason": "unclaimed", "prompt_seq": N }` — the prompt at that sequence waited past `nats_lease_acquisition_timeout_secs` (default 60) without a worker lease.
- `{ "status": "stalled", "reason": "worker_lost", "prompt_seq": N }` — a worker wrote fenced output for that prompt's turn, no lease is held, and the follower watchdog's missing-lease grace has passed since the worker's last timestamped log write. An approval decision records no timestamp, so a turn whose newest worker row is the decision reports `running` until the worker's next timestamped write.

A lease present, a young prompt, or an approval gate still reports `running`/`awaiting_approval`, and a worker that claims the prompt later turns the state back to `running` on the next read — nothing is written to the log. `last_turn` keeps describing the last `turn_end`, `error` or `cancel`, so a stalled turn no longer masquerades as a finished one. `canPrompt` and `canCancel` stay true so clients can settle the stalled prompt by hand.

#### Add reserved output-control parameters (`head_lines`, `tail_lines`, `max_output_bytes`) to command templates and disable per-line clipping when `max_output_bytes` is explicit on bash paths.

- Command templates automatically expose `head_lines`, `tail_lines`, and `max_output_bytes` alongside `timeout_secs`. Declaring any of these names in a template's `parameters` map fails at load time.
- Passing `max_output_bytes` explicitly disables per-line middle clipping across `bash_exec`, `bash_spawn` wait and status outputs, `read_exec_log`, command templates, and the in-process `bash` script tool.
- Command-template truncation hints omit `read_exec_log` and reference only `max_output_bytes`, `head_lines`, and `tail_lines`.
- Templates can declare optional `output:` defaults for `head_lines`, `tail_lines`, and `max_output_bytes`. Non-negative integers only; unknown keys and invalid defaults fail loading. Caller arguments override each field independently. A template-set byte limit also disables per-line clipping.
- Ship `gh_issue_view` and `jira_view` with a default byte limit of 65536.

Before upgrading, rename or remove template parameters named `head_lines`, `tail_lines`, or `max_output_bytes`. Templates supplied through explicit `--tool`/`--tools-dir` configs fail at startup if they declare these names; auto-discovered package templates with colliding parameters are skipped with a warning.

### Fixes

- ground interviews in research and clarify plan handoffs (#2659)
- delete a session's rows without leaving purge markers (#2663)
- keep leases expiring, and leave expiring markers on release (#2675)
- compact sub-agent session wait transcripts (#2684)
- stop deletions leaving permanent markers in sessions, plans and attachments (#2686)
- anchor sub-agent status rows to tool calls (#2699)
- include tool discoveries in session title context (#2696)
- Bound note bodies returned by `list_notes` to concise previews. Use `get_note` to read full note contents.
- Show runtime notes (time budget, sub-agent start, turn interruption, conversation summary) as a short dim line in the TUI and CLI output instead of the raw text sent to the model. The time budget note now reads like `⏱ 526m 40s elapsed · 913m 19s left of 1440m`, and the TUI detail view still shows the full note.
- Display sub-agent session waits as a single call line and a single result summary in the transcript, preserving status, wait expiry, early-stop reasons, and brief diagnostics. Fix session call templates falling back to raw arguments when abbreviating session IDs.
- Deleting a session or a plan document no longer leaves markers that stay in NATS forever. Purges of a session's metadata keys in `harnx_sessions`, and of plan documents in `harnx_plans`, now leave markers that expire after an hour; A2A records keep their permanent tombstones, which stop a deleted record from being created again. Opening the session metadata store or the plans bucket allows the per-message TTLs this needs on a bucket an older build created, and until something from this build has opened it, deletions leave permanent markers as before. Deleting a session's attachments now leaves nothing in `harnx_attachments`, where the object store used to keep a metadata entry marked deleted for each object. Markers left by earlier builds stay until their bucket is recreated.
- Bound retained background bash process results and cached diffs with a 30-minute exit TTL and a 128-result cap. Keep in-flight calls working after eviction and report recently evicted execution IDs as finished and no longer tracked.
- Fix `harnx info agent <name>` dropping tool-server tools (bash_exec, fs_*, plans_*, …) from `use_tools`: explicit selectors now stay verbatim in the rendered dump even when no local tool declaration exists, since those tools are only declared by workers at runtime. Toolsets still expand, output is deduplicated in selector order, and glob selectors (including `*`) are kept alongside the names they match locally instead of silently shrinking to builtins. Also route `.info tools` through the worker like `.list tools`, so interactive sessions list the agent's actual tools rather than synthetic handoff declarations; without an active session the command now reports an error like the other operator tool commands.
- The tool invocation journal bucket (`harnx_tool_invocations`) is now S2-compressed. An existing bucket is switched over when a tool server or worker next opens the journal; each NATS server applies the change to its copy after it restarts, and only to blocks it writes or rewrites from then on, so rows already on disk stay uncompressed until their block is rewritten.
- Deleting a session no longer leaves a purge marker in the tool invocation journal for every tool call the session made. Rows are removed with one filtered stream purge, and deletion no longer scans the whole bucket for rows in the layout used before October 2026; those rows, and markers left by earlier deletions, stay until the `harnx_tool_invocations` bucket is recreated.
- A session that was deleted and then started again under the same agent and name can run tools again. Deleting a session leaves a tombstone in the tool invocation journal, and it used to refuse every later tool call in a session with that agent and name, forever; it now refuses them for an hour and then expires. Tombstones left by earlier builds stop refusing calls once they are an hour old, but stay in the `harnx_tool_invocations` bucket. Journal rows for tool calls made outside any session, which nothing deleted, now expire a week after their last write; rows written before the upgrade stay. Opening the journal turns on per-message TTLs for an existing bucket, and until a tool server or worker from this build has done that, tombstones and rows are written without a TTL as before.
- A session lease taken after its key was released, reclaimed, deleted or expired now carries its TTL from the start. It used to be written without one until the holder's first renewal, about 10 seconds later, so a worker that died in that window held the session forever: other workers waited on a TTL that never came, and session GC treated the session as active. Releasing, reclaiming or deleting a lease also now leaves a purge marker that expires after an hour, where it used to leave a marker that stayed in `harnx_leases` for good. Markers left by earlier builds go when their key is leased again or their session is deleted.
- Reserve session metadata before creating a transcript stream for an explicit session ID. Failed metadata writes and rejected worker activations no longer leave empty or error-only session streams behind.
- Note tools now accept bare note IDs and full note URLs consistently.
- `sandbox_connect` without an ID now reuses the sandbox already bound to the invoking session instead of always creating a new `SandboxClaim`; a claim is created only when no usable binding exists. A stored binding with an unknown version or blank ID no longer blocks connecting and is replaced by the new binding. Fixes #2633.
- Keep script tool progress ordered during concurrent callbacks and cap individual trace lines so long names or arguments don't hide newer completions. Validate media attachment CIDs in URI-only embedded resources the same way as resource links.
- Keep sub-agent status rows beside their originating tool calls when reopening TUI sessions, without appending completed rows from compacted history.
- Strip leading thinking blocks from sub-agent delegation responses and exclude child reasoning from termination diagnostics returned to the parent. Child session logs and CLI output keep their original thinking content.
- Make `time_wait` and `time_wait_until` stop before the caller's run deadline with `stopped_by: "caller_deadline"`, leaving time to report back before the run is cancelled.
- Improve session titles by including tool arguments and results, retaining initial discoveries and recent progress within a bounded transcript.
- Tool results that harnx prints to a pipe or file are no longer cut to the width of the terminal it was started from, or to 80 columns when `TERM` is set without a terminal; they get the same limits as when no terminal is attached.

#### Eliminate busy activation re-polling through JetStream (#2636).

When a session was busy — a turn already running on the same worker, or its lease held by a foreign worker — every other activation for it was NAKed back with a 10-12s delay and cycled through the broker until the session freed up: 88% of activation deliveries on staging were these busy re-polls, each one burning an admission permit, preflight reads and delivery budget, and adding the NAK delay to every wake. A worker now parks a busy delivery on a busy waiter instead: a task outside the admission permits that keeps the delivery's progress heartbeats going, so JetStream holds the current delivery without advancing its delivery count while parked, and claims through the normal path the moment the session actually frees — woken by this worker's own release notification, by the lease key disappearing from KV, or by a recheck timer that bounds a dropped watch. Live-holder exclusion and stale-holder fencing are unchanged, since every wake re-runs the full claim path.

This also fixes the delivery-limit loss a busy session could cause: parking doesn't advance the current JetStream delivery count or trigger the worker's `MAX_ACTIVATION_DELIVERIES` termination, so an activation queued behind a long turn stays alive and runs when the session frees. Busy deferrals that fall back to the broker — past the waiter capacity or the six-hour busy-wait budget — also don't themselves trigger the worker limit. Those NAKs still increment JetStream's shared delivery count, so after enough busy redeliveries, one later non-busy error can reach the worker limit and terminate the activation. A busy-only cycle is bounded by the consumer's own `max_deliver` backstop (200). Waiters are bounded per session (default 4) and worker-wide (per-session capacity times admission concurrency, 32 by default); the capacity and busy-wait budget are test-tunable today, not yet operator settings. Past the capacity or budget, the delivery falls back to a delayed NAK instead of remaining parked indefinitely. Shutdown sends parked waiters an un-delayed NAK. Shared-route workers can receive it immediately; worker-targeted deliveries remain on their worker-specific route and require the owning frontend to restart a worker on that route.

Claim metrics are corrected along the way: a busy foreign-lease deferral now counts `outcome="busy_foreign"` (previously miscounted as `preflight_not_ready`), waiter overflow counts `outcome="busy_overflow"`, and `preflight_not_ready` only counts preflights that actually settled a delivery. New gauge `harnx_worker_busy_waiters` and histogram phase `busy_wait` cover the parked state. Documentation of delayed-NAK/backoff interaction was also corrected: nats-server schedules a `+NAK <delay>` on delivery k after `delay - ack_wait + backoff[k-1]`, which this consumer's `backoff[0] == ack_wait` keeps at exactly `delay` on steady deliveries.

#### Map LiteLLM's current `gemini` provider key in `scripts/update_models.py` (keeping the legacy `google_ai` alias), so the weekly catalog refresh ingests Gemini pricing again instead of silently keeping stale entries. Refresh the Gemini block of `models.yaml` from the live registry: cached-token calls now have `cache_read_price` for the whole Gemini 2.5+ family, and stale input/output prices are corrected (e.g. `gemini-2.5-pro` was listed at $0, `gemini-3.6-flash` at the wrong rate). Curated entries and request patches are preserved.

Skip chat entries whose `supported_output_modalities` excludes text — LiteLLM tags the audio-only Lyria music models and `gemini-2.5-pro-preview-tts` as mode `chat`, but the shipped chat-completions transport parses text output only, so they never become selectable chat models.

Add `harnx_llm_unpriced_calls_total` so a call with nonzero tokens that cannot be priced (missing input, output, or cache price) is counted instead of vanishing from all spend metrics. `Model::cost_usd` still refuses to estimate missing costs.

#### Replace the script-mode `bash` placeholder description with a generated guide covering available commands, schema-derived tool synopses, quoting, Monty Python, exit codes and execution limits. Include a tool-specific pipeline when a compatible file reader is available, and show binary attachment creation only when the tool schema supports base64 encoding.

Probe attachment metadata (`stat`, `test -f`) without downloading file contents or consuming cache budget. Allow distinct attachments to download concurrently, with atomic cache-budget reservations that prevent in-flight downloads from exceeding the byte limit. Fail fast with a clear error when the attachment cache is full.

#### Fix TUI transcript browse actions (`d` delete, `e` edit, `r` rewind) silently doing nothing on tool-call rows (#2557).

Tool-call rows now carry their session log sequence number both for live sessions and for reloaded/remote sessions, so delete and rewind work on them. Deleting a tool call also removes its paired tool results, including any approval entries journaled between them; rewinding to a tool round keeps the paired tool results (including when approval entries sit between the calls and results) and drops everything after the round (`.rewind` on a tool-calls sequence number no longer errors). Actions that cannot apply to the focused item — editing a non-user message, rewinding or deleting an item without a sequence number — now show a short notice in the footer instead of doing nothing. Delete, edit and rewind are refused with a footer notice while a turn is running (a confirmation opened before the turn started is dropped on confirm too), since mutating history mid-turn races the worker; a failed clipboard copy now shows "Copy failed" instead of a success notice.

## 0.34.20 (2026-11-04)

### Features

- add write_attachment tool to fs and sandbox toolsets (#2566)

#### Enable in-process script execution for the synthesized `bash` tool in script mode.

When `bash_tools` resolves to inner tools, the synthesized `bash` tool runs scripts in an isolated BashKit subshell with an in-process virtual filesystem (`/tmp`), no host filesystem access, and no network access. Inner tools are exposed as commands with kebab-case options mapped from their JSON schemas, plus `--json` input overrides and `-o json|text` output formatting. Includes built-in `tools [pattern]` catalog discovery and `<tool> --help`. Inner tool calls invoke hooks and enforce a concurrency cap (default 8). Tools requiring interactive approval fail fast with exit code 3 (`needs approval: <tool>; call it directly instead of from bash`).

If a worker restarts while a script runs, the call is reported as interrupted and is never automatically re-run.

Note: while `bash_tools` is active, the bare tool name `bash` is replaced by script mode; qualified names like `<server>_bash` continue to work. Mixed-version clusters: older workers silently ignore a frontmatter `bash_tools` field (frontmatter parsing is lenient), but they cannot load persisted session overrides carrying `bash_tools` (session metadata uses strict field checking). Upgrade all workers before setting `bash_tools` overrides.

### Fixes

- `session/get` now reports how the session's last turn ended in `last_turn`: `completed`, `error` with the worker's message, `timed_out` with its deadline, or `interrupted`. A client that reconnects after a run ended can tell a failed turn from a finished one, which `state` and `history_snapshot` don't show.

#### Add fs_write_attachment to copy session attachments into files, including in sandboxes.

Sandbox operators must update the sandbox pod image or manifest to run `harnx-fs-tools` with `--sandbox-transport` (or `HARNX_FS_SANDBOX_TRANSPORT=1`) and replace existing pods so the gateway can deliver attachment bytes via `write_bytes`.

`--sandbox-transport` and `HARNX_FS_SANDBOX_TRANSPORT=1` work only with `--mcp-http`; other modes exit at startup, so don't set the environment variable on shared manifests used by non-HTTP fs servers.

## 0.34.19 (2026-11-03)

### Features

#### Add `bash_tools` agent configuration field and session override (`.set bash_tools`) to support script mode.

When `bash_tools` is set and resolves to available tools, Harnx synthesizes a single `bash` tool declaration whose parameters mirror `bash_exec` and whose description lists the inner tools available to scripts. The field accepts YAML lists or comma-separated strings with the same wildcard, brace expansion, and toolset selector syntax as `use_tools`. Excluded control tools (`switch_agent`, `*_session_handoff`, `ask_user`) and `bash` itself cannot be placed in `bash_tools`.

While `bash_tools` resolves to tools, the name `bash` is reserved for script mode: an external tool of the same name is not exposed, and a `bash` call fails closed with a clear error rather than routing to it. Script execution itself is under development; in this release, calling the synthesized `bash` tool returns that error.

Mixed-version deployments: session metadata carrying a `bash_tools` override uses strict field checking (`deny_unknown_fields`), so worker binaries older than this release cannot load it. The failure counts against the activation failure budget: after 10 failed deliveries an older worker records a durable session `Error` and terminates the activation. Upgrade all workers before setting `bash_tools` overrides.

### Fixes

- update assistant-ui (#2560)
- update dependency @ag-ui/client to v1.0.3 (#2563)
- update dependency @assistant-ui/react-markdown to v0.14.24 (#2564)
- update dependency @assistant-ui/react-syntax-highlighter to v0.14.7 (#2567)
- update rust crate a2a_lf to v0.4.2 (#2568)
- update rust crate a2a_pb to v0.3.2 (#2578)
- Return HTTP 409 with the rejection reason when an AG-UI run prompt is rejected, instead of opening a stream that can hang.
- Bound plan, task, and note listings to 20 items by default (maximum 100), return `{items, next_cursor}` for key-based pagination, and fetch only page document bodies. Plan listings default to the caller's session; use `all_sessions: true` to list every session. Count tasks and notes from live keys and renew activity only for returned plans. Document cursor handling and filtered task pages in agent instructions.
- Add the internal plumbing that script mode will use to run tool calls from inside a `bash` script: a lossless single-call evaluator in the engine, a forked tool context that defers approvals and keeps inner calls out of the transcript, and a runtime executor that enforces `bash_tools`, caps concurrency and call counts, and rolls inner-call progress into the outer `bash` row. Payload limits are checked again after PreToolUse argument mutations, before provider dispatch. Post-hook notices from detached hook tasks now reach the session that triggered them.

#### Bound the `ToolResults` session-log entry by the broker's `max_payload`: a tool reply that passed the tool server's JSON size check can still overflow its YAML entry and wedge the session forever (#2555). The biggest outputs of an oversized round are degraded first into the same recoverable size error the tool server produces, with the original retained as a `cid:media:` attachment. Orphan repair applies the same bound, so a session already stuck with a journaled oversized reply recovers on its next message. Typed size rejections terminate the current activation on its first failure instead of retrying it ten times, recording an Error entry when it fits. Later user messages can start a fresh activation.

Size-error fallbacks only replace outputs when they shrink and only claim attachment retention when storage succeeded. Shorter messages are tried even when the full error would grow an output, so rounds with many small results can still fit. Metadata lookup failures now warn before degrading without retention.

## 0.34.18 (2026-10-31)

### Features

- refresh models and harden provider fallback (#2496)
- Accept AG-UI messages with non-standard roles such as `reasoning`. The server now ignores unknown roles instead of rejecting them with a 400 error. TUI, CLI `prompt` on a TTY, and Web UI now render thinking content in a distinct style instead of showing literal `<think>` tags. Web UI shows live reasoning in a collapsible Thinking block.

### Fixes

- unblock the weekly models.yaml refresh (#2479)
- request reasoning summaries for new OpenAI models (#2480)
- use LiteLLM's supports_reasoning for OpenAI summaries (#2481)
- qualify worker Web UI session links by cluster (#2487)
- keep queued prompts visible during active runs (#2489)
- preserve continuation state in compaction prompts (#2534)
- record v0.34.17 on main and push release refs atomically (#2535)
- Validate saved A2A approval replies consistently during immediate delivery and recovery. Mismatched history leaves the accepted intent unresolved instead of delivering a decision.
- Improve packaged and example compaction prompts to retain plan references, task progress, important changed files, decisions, and pending work across repeated summaries.
- Record the lease holder's process identity (pid, a one-way hash of the host identity, and on Linux process start time) in session lease records, and let a worker on Linux reclaim the lease immediately when that holder is provably dead on the same host, instead of waiting out the lease TTL. This removes the roughly 30-second stall when re-running a session after a one-shot `harnx prompt` exited on `--timeout-secs` and killed its local worker. Any uncertainty — old records without the identity, a different host or pid namespace, a live pid, or a platform that can't record a strong host identity — keeps the previous TTL-only behavior.
- Web UI tool-call cards and ACP clients now show sub-agent progress (title, status, and token usage) on the parent's tool call.
- Show queued Web UI messages immediately and allow another message while the agent session is busy.
- Include the cluster in worker-recorded Web UI links so they reach the correct agent when the worker and Web UI use different default clusters.

#### Fixed running tasks failing with "injected user row has no admission identity" when a mid-turn compaction re-logged injected prompts or runtime notes.

Messages queued during a running task now keep their admission identity when carried into the model's context, and replayed runtime notes (sub-agent starts and interrupt notices) are marked as non-executable context, so compacting the session mid-turn can no longer turn them into prompts the worker refuses to run. Admission verification now checks exactly the messages queued for injection instead of re-scanning history, which also stops old compaction copies from being mistaken for competing input, and the injection cursor no longer re-delivers messages after an edit re-sequences the log. Prompt admission now rejects caller-supplied message ids that use the reserved `runtime-note-v1-` and `timing-v1-` prefixes on every admission path — ordinary prompts, tool confirmations and fixed-ticket admission — so a client prompt can never be filed as runtime context. Fixed-admission invocation ids are checked against the same reserved prefixes, because A2A republish appends the prompt under that id; and a reserved id that already names a durable runtime-note row is rejected instead of being returned as an existing prompt.

Clearing a session (`/empty` on a live session, or replaying a `clear` entry) now also drops the stored compaction summary, so the next model request no longer includes a summary of conversation history that no longer exists.

**Recovery for sessions already hit by the old bug:** a session containing a broken ID-less row still fails that activation, but is not wedged. The failed activation durably records an `Error` entry (unless the process lost its lease mid-failure), which terminates the turn that the broken row was pending for. Submitting a new prompt then starts a clean turn and the session works again. Only if no terminator was written at all (lease loss, append failure, hard process death) do you need to cancel the stuck turn or rewind the session before continuing. There is no automatic text-based repair: prefix lookalikes are deliberately kept executable.

#### Refresh agent fallbacks with GPT-6.1 Sol for coding and judgment, GPT-6.1 Terra for writing, visual work and research, and Claude Haiku 5.5 for small tasks and compaction. Preserve compatible Terra request settings and Haiku adaptive thinking through catalog refreshes.

Upgrade GLM 5 slots to Bedrock GLM 5.3 with explicit high reasoning effort, and reasoning-heavy Gemini fallbacks to Gemini 4 Argon. Atlas tries Argon after both Sol routes. Route native Gemini streaming requests correctly and keep Argon within the supported per-request output and unified context limits.

Prefer Luna for all compactors and Hestia, replace the compactors' 4K-output Bedrock GLM fallback with Luna, and add MiniMax M3.1 Flash as Hestia's direct fallback at low effort. Offer optional direct Z.AI routing while retaining Bedrock. Preserve MiniMax and GLM reasoning during tool continuation. Try another model on specific model availability errors or incompatible image/context input, without cooling down models solely for request incompatibility; malformed requests still stop the chain.

Collect the Codex backend's required event stream for non-streaming callers so subscription-based compaction also works when streaming is disabled.

Reject filtered Codex partial responses, retain custom Argon request patches during regeneration, and apply thinking binding controls on Vertex so compacted conversations can continue. Clarify how to merge optional provider settings with existing package overrides.

#### Recovered failed tool calls now use the partial result stored with the journaled reply, even if it changed during replay. Recovered sub-agent progress includes the parent's tool call ID so clients can match it to the original call.

The Web UI no longer shows a second row for a failed sub-agent call when progress arrives after the row was restored from the call's partial result.

## 0.34.17 (2026-10-27)

### Features

- Resume A2A tool approvals with plain-text replies on the same task, including context-only Jira replies. Persist exact-generation reply intent and dedupe, preserve rejection reasons for the model, and support cancellation while awaiting approval.
- Browse archived session history with `harnx dump session --before-compaction`, using an exact compaction sequence or a quoted count such as `"2 back"`. Text dump markers now print commands to open each earlier window; JSON/YAML exports remain unchanged.
- Reserve target child session ID during handoff tool execution and include it in the handoff tool result. The result now includes the target agent and child session ID in text (`Handing off to <agent>; target session: <id>.`) and in a structured `handoff: {agent, session_id}` marker without a user-only audience restriction. Parent model context and session dumps now include the target session ID, and web and TUI interfaces render a static navigable row linking to the child session. Issue #1834.
- Add exact-request tool approval decisions with worker-side request generation fencing. Retrying an already-decided live approval now reactivates its original invocation without appending a prompt.
- Add a typed runtime follower that returns pending tool approval separately from terminal completion while preserving live event streaming and the original invocation across approval segments.
- Add an invocation-scoped runtime progress query that distinguishes pending tool approval from running and terminal prompts, with serializable approval references for coordinated frontends.
- Add read-only `session/history` JSON-RPC and HTTP history pages for browsing archived conversation windows. Pages preserve complete tool rounds, include linked compaction summaries, and use session-scoped cursors without changing the agent's context.
- Workers record web_session_url in session metadata for handoff, sub-agent, and A2A sessions when configured with serve_public_url (HARNX_SERVE_PUBLIC_URL). The URL is recorded before the first turn using the session's own agent and ID. harnx-serve remains authoritative and replaces worker-recorded entries. Issue #2459.

### Fixes

- unblock the weekly models.yaml refresh (#2479)
- request reasoning summaries for new OpenAI models (#2480)
- use LiteLLM's supports_reasoning for OpenAI summaries (#2481)
- Add durable A2A HITL checkpoints and exact-request reply receipts, with monotonic status event cursors and reply dedupe mappings retained after task retirement.
- Fix A2A recovery and failed publication handling so execution deadline expiry settles tasks as canceled, including tasks waiting for tool approval. Foreground task reads now recover ownerless working approval continuations instead of leaving them stranded.
- Verify same-round A2A tool approvals and duplicate/conflicting replies across independent replicas. Document plain-text approval replies, parked-task recovery, rollout requirements and the existing invocation deadline.
- Park A2A tool approval requests at INPUT_REQUIRED with a plain-text challenge instead of automatically denying them. Preserve the fixed invocation and accumulated answer across publisher segments, and keep suspension publication failures retryable without failing the turn.
- Recover parked A2A tool approvals and accepted replies across backend restarts and replica changes. Recovery follows the original invocation, preserves full rejection notes and reply deduplication, and picks up decisions made by other frontends without admitting another prompt.
- Return interrupted A2A tasks from blocking sends and close SSE responses at InputRequired or AuthRequired without treating the task as terminal. Add a task-local response cursor for waits after an approval reply.
- Classify Bedrock streaming validation and access-denied exceptions as non-retryable errors instead of transient server failures. Preserve the parsed exception payload when no string message is supplied, including legacy base64 frames. Unknown stream exceptions keep their existing transient handling.
- Keep tool-heavy turns running when best-effort preflight compaction fails. Report the compaction failure and try the next request with the original history, while still stopping for interruption or an expired deadline. Compaction after a provider context-window rejection remains required before retrying.
- Add "Show earlier history" action to compaction markers in web, loading pre-compaction transcript windows through `session/history` with cursor paging and nested walk-back.
- Show the latest compaction summary before kept and later messages across session history snapshots, the web interface, the TUI, the CLI session dump, ACP session loading, and TUI dump overlays. Add compaction metadata to session/get and live snapshots, and summary/range fields to compaction completion events. Keep archived messages in the TUI marker detail view without repeating them inline. Strip terminal control characters from replayed compaction notices in CLI dump.
- Keep remote session followers connected after temporary compaction-history read failures, and preserve session control state when transcript projection fails.
- Strip inline base64 data URLs and structured image/audio payloads from compaction transcripts and fit summarizer input to its model's estimated context budget. Reduce tool output and older messages first, preserve recent requests and replies when they fit, and use marked excerpts or counted omissions for oversized histories. Excerpt larger latest messages first so a large reply doesn't erase a short request. Avoid repeated full-transcript rendering while fitting large sessions.
- Keep the latest user prompt and recent complete tool rounds after compaction when the final turn exceeds the keep-recent token budget, instead of dropping the entire turn. Preserve the final reply when it fits even if the preceding tool round is too large.
- Update compaction prompts to preserve user requests and agent replies. Short requests and questions are quoted directly, while long exchanges retain key results, numbers, warnings, and recommendations with greatest weight on the latest turn.
- Recover from provider context-window errors by compacting session history and retrying the failed request once, including the first request of a turn. Keep newly submitted input verbatim during recovery, preserve request-only patches, and report when a request still fails after compaction. Recognize context overflow in HTTP and streaming errors from Gemini, OpenAI-compatible providers, Anthropic, and Bedrock.
- Clamp session compaction thresholds to 90% of the model input limit and lower the default threshold to 150,000 tokens.
- Keep missing pod IP diagnostics consistent when sandbox activation times out during a Kubernetes lookup, without misreporting cancellations or API failures as pod IP timeouts.
- Compress oversized context between completed tool rounds so long-running turns can continue without repeating user prompts or restoring archived tool results. Include system prompts, tool definitions and images in the preflight estimate. Keep live web and TUI transcripts streaming through compaction snapshots.
- Browse earlier TUI history by selecting a compaction marker with Up and pressing Enter. Archived transcripts open fullscreen and read-only, with earlier compaction markers opening another level. Escape returns one level without changing the current session or its default transcript.

#### Bound MCP bridge results to 32 KiB of serialized JSON by default, configurable

with `--max-result-bytes` or `HARNX_MCP_MAX_RESULT_BYTES`. Preserve oversized
parts as MIME-aware session attachments with previews or resource links, and
hydrate attached images before the next model request. Add UTF-8 byte paging
for large text/JSON originals. Bound native and bridged terminal replies before
journal storage and NATS delivery without losing successful sibling calls;
real infrastructure failures remain fatal. Fixes [#2431](https://github.com/dobesv/harnx/issues/2431).

## 0.34.16 (2026-10-16)

### Features

- Users.yaml entries can declare optional groups and roles that are merged into caller memberships in harnx serve and A2A.

#### Add `timeout_secs` to AG-UI and JSON-RPC session/prompt APIs, allowing HTTP clients

to shorten (but not extend) configured run limits. Deadline terminations emit explicit
RUN_ERROR on local/remote follow and replay, distinguishable from manual cancellation.

#### Deliver persisted current-run timing notices at safe pre-model boundaries in agent and sub-agent runs when timing milestones are due. Initial notice includes admission timestamp, elapsed time, and deadline if set. Deadline warnings at 50%/75%/90% budget thresholds, elapsed updates every 15 minutes. Notices are informative context, not executable prompts, and persist durably across replays and compaction.

Deployment requires a coordinated hard cutover: stop all old runtime readers before new always-on receipt writers start. Rollback must retain receipt-compatible readers; draining work does not make saved histories safe for pre-receipt binaries. Follow “Timing receipt compatibility cutover and rollback” in `docs/kubernetes-deployment.md`.

### Fixes

- prefer complete Responses tool-call arguments over deltas (#2412)
- OpenAI and Codex tool calls now take their arguments from the complete string the Responses API sends when each call finishes, instead of the streamed fragments, and harnx logs a warning if the two ever differ.
- Tool and hook servers now retain registration on shutdown by default, letting the 90-second bucket TTL handle cleanup. This fixes a bug where a terminating replica would delete a shared registration key that surviving replicas still need, causing discovery gaps of up to 30 seconds. The default `RegistrationShutdown::Expire` policy is safe for both singleton and HA deployments. The explicit `DeleteIfCurrent` policy is preserved for backward compatibility but is now documented as unsafe for shared keys. Hook servers no longer delete their registration on shutdown. Registrations now correctly expire up to 90 seconds after the final refresh rather than being immediately removed. Issue #2409.

## 0.34.15 (2026-10-14)

### Features

- add user alias configuration for HTTP and A2A callers (#2389)

#### feat(a2a-server): add harnx-a2a-server binary for A2A 1.0 JSON-RPC and SSE agent exports (#2315)

Add `harnx-a2a-server` to expose explicitly selected harnx agents over the Agent2Agent (A2A 1.0) protocol. Each agent receives a dedicated JSON-RPC endpoint and Agent Card under `/agents/{name}`.

Key features:
- **Server-allocated contexts**: Context IDs match durable harnx session IDs; task IDs use `{contextId}.{uuid}`.
- **Durable task lifecycle**: Supervised turn execution with unary (`SendMessage`, `GetTask`, `CancelTask`, `ListTasks`) and SSE streaming (`SendStreamingMessage`, `SubscribeToTask`) methods.
- **Message deduplication**: In-memory LRU cache for new sessions and session KV deduplication for subsequent turns by `messageId`.
- **Payload mapping**: Structured data parts rendered as fenced JSON blocks for the LLM; inline image raw files passed as multimodal media inputs; rendered data capped by `--max-data-part-bytes`.
- **Input compatibility**: Accepts A2A 0.3 method aliases, legacy `blocking`, and relaxed enum formats, emitting canonical A2A 1.0 responses.
- **User isolation**: Optional `--user-id-header` mode ensures sessions and tasks are restricted to their authenticated owners.

Task listing uses per-session metadata indexes and loads only requested page records (plus records needed for reconciliation or filters). Streaming keeps 100 ms deltas and fresh live snapshots for GetTask and reconnects, with intermediate artifact persistence at most every 2 seconds and full final persistence. Blocking sends wait on completion notifications instead of polling KV. After a server crash, interrupted tasks keep the last durable artifact snapshot, which can trail live output.

New contexts start with empty task indexes without scanning the shared bucket. Task indexes migrate legacy sessions on first access. Stop old servers before starting a new version against the same bucket. After a downgrade to a pre-index build, delete affected sessions’ `a2a/index` keys before re-upgrading so they are rebuilt. Index size is bounded by the bucket/broker limit; terminal tasks are retained.

#### feat(access): optional access rules for harnx-serve and harnx-a2a-server (#2316)

Add optional identity-based access control rules (`access.yaml`) gating agents, sessions, and attachments in `harnx-serve` and `harnx-a2a-server`:
- Load rules from `<config_dir>/access.yaml` or an explicit path via `--access-rules <PATH>` / `HARNX_ACCESS_RULES`. When no file is present and no flag/env is supplied, access control is disabled and existing behavior is preserved.
- When access rules are active, require trusted caller identity sources (`serve_user_id_sources` / `--user-id-source` in `harnx-serve`, `--user-id-header` in `harnx-a2a-server`); startup fails closed if rules are active without configured identity sources.
- Protected endpoints (`/v1/agents*` and `/v1/cid/*` in `harnx-serve`, all export and discovery routes in `harnx-a2a-server`) return HTTP 401 Unauthorized when a request lacks caller identity.
- Rule matching uses case-sensitive whole-string globs across agent references and user identity strings (where `*` spans commas, supporting full DN strings). Rules define `prompt` and `admin` scopes (omitted scopes default to `[prompt]`). Matching scopes union across rules.
- Agents without granted scope are hidden from listings and return 404 (or JSON-RPC `-32001` in A2A).
- Gated session access: callers with `prompt` scope can create sessions and access sessions they own; callers with `admin` scope can view, operate, and compact any session (including legacy sessions without owner `user_id`). Creating a new session or context requires `prompt` scope; callers with only `admin` receive HTTP 403 in `harnx-serve` or JSON-RPC `-32010` in `harnx-a2a-server`.
- In `harnx-serve`, callers must reserve a session ID via `POST /v1/agents/{agent}/sessions` before prompting when access rules are active.
- Gated CID retrieval (`/v1/cid/*`): attachments and plans are authorized against the owning session's access rules. When rules are enabled, responses emit `Cache-Control: private, no-store` (operators should purge shared caches when turning rules on).
- Agent reference matching: `harnx-serve` matches against display references (`agent` on the default cluster, `agent@cluster` otherwise); `harnx-a2a-server` matches against internal agent references (`agent` or `agent@cluster`), not public export aliases.

#### feat(access): group and role access rules for harnx-serve and harnx-a2a-server (#2369)

Extend trusted request identity and access control rules with group and role memberships:
- Configure trusted group and role headers via `serve_group_headers` / `serve_role_headers` in `config.yaml`, environment variables `HARNX_SERVE_GROUP_HEADERS` / `HARNX_SERVE_ROLE_HEADERS`, or repeatable `--group-header <NAME>` and `--role-header <NAME>` CLI flags in `harnx-serve`.
- Configure trusted group and role headers via repeatable `--group-header <NAME>` and `--role-header <NAME>` CLI flags in `harnx-a2a-server`.
- No membership headers are trusted by default; unconfigured client headers are ignored. Header names are validated at startup.
- All configured membership headers contribute values; repeated headers and comma-delimited tokens are split, trimmed, and empty tokens are dropped. Any header byte failing UTF-8 conversion fails closed immediately with HTTP 401 (JSON-RPC code `-32000`) without echoing header contents.
- Access rules support distinct `users`, `groups`, and `roles` selector categories. Each category defaults to an empty list; rules require at least one non-empty selector category. Users, groups, and roles form distinct namespaces that never match across categories.
- Rule matching uses OR semantics across selector categories: a rule matches when its agent glob matches and at least one user, group, or role selector matches. Caller scopes union across all matching rules.
- Group and role rules can be group-only, role-only, or mixed with users. Existing user-only access rules remain fully compatible.
- Memberships are request-local and evaluated per request; revoking or altering a membership takes effect on the next HTTP request and is never persisted in session metadata, task storage, or NATS properties.
- Groups and roles do not replace caller authentication: protected endpoints still require a trusted user identity. Memberships grant scopes but never satisfy session ownership, which remains tied solely to immutable user IDs. Admin scope granted by any matching rule allows managing sessions across all users.

#### feat(session): record user identity with each session (#2295)

Add user identity tracking to canonical session metadata:
- Store an opaque user identity string in session property `user_id` when a session is created. Identity is immutable and never overwritten on subsequent turns.
- Configure default user identity globally via `user_id` in `config.yaml` or `HARNX_USER_ID` (including `.env`).
- Configure cluster-level default user identity via `user_id` in `nats_servers/<cluster>.yaml`.
- Support request-derived user identity in `harnx-serve` via `serve_user_id_sources` in `config.yaml`, `HARNX_SERVE_USER_ID_SOURCES`, or repeated `--user-id-source` CLI flags.
- Identity sources support `header:NAME`, `cookie:NAME`, and bare `NAME` syntax with first-present-wins evaluation and fail-closed validation (HTTP 401 on empty or malformed values).
- Expose `user_id` in `harnx-serve` session summaries and Web UI `SessionRef`.
- Handoff sessions inherit the source session's `user_id`, like sub-agent sessions.
- `session/cancel` on a session that was never prompted is now a no-op, and `session/compact` on one returns 404 (JSON-RPC `-32001`), so control calls can't create a session without its request identity.

#### feat(access): optional startup user alias configuration (#2317)

Add optional user alias configuration (`users.yaml`) to expand authenticated caller identities for access checks and session visibility in `harnx-serve` and `harnx-a2a-server`:
- Load aliases once at startup from the default configuration directory (`<config_dir>/users.yaml`). When absent, alias expansion is skipped and callers retain their single authenticated identity. Present but malformed files (invalid YAML, empty, whitespace-only, comment-only, null documents, or schema violations) fail startup immediately with path context.
- Configuration is a top-level YAML sequence of entries with required `name` and `identities` fields; unknown fields are rejected. The `name` field is display metadata, never treated as an authenticated principal. An empty sequence or empty `identities` list is a valid no-op.
- Caller identity lookup scans entries in order and returns identities from the first matching entry. Matching is exact and case-sensitive. Overlapping entries do not merge (no transitive union), duplicate identities in an entry are silently accepted, and unmatched callers retain their singleton identity.
- Expanded identities apply only to caller authorization checks (agent visibility and session access under access rules). Original caller identity is preserved: new sessions in `harnx-serve` record the incoming raw user ID in session metadata, and new contexts in `harnx-a2a-server` record the raw user ID in the A2A binding. Stored session owners are never expanded.
- In `harnx-serve`, requests remain unrestricted when access rules (`access.yaml`) are absent; aliases alone never restrict access. In `harnx-a2a-server` without access rules, owner isolation checks accept stored owners contained in the caller's expanded identities, while preserving anonymous access and rejecting mixed anonymous/authenticated access.
- Request-local group and role memberships remain unexpanded and distinct from user identities.
- Alias configuration affects authorization boundaries and should be edited only by trusted operators.

### Fixes

- keep tests off the developer's shared local NATS broker (#2371)
- let agents run the test suite inside harnx's sandbox (#2373)
- update dependency @ag-ui/client to v1.0.2 (#2379)
- run harnx-sandbox-run's integration tests and keep symlinked grants (#2378)
- keep each session's cancel fence to its own log (#2393)
- keep waking sandboxes alive against idle watcher (#2406)
- Include buffered A2A output in the current artifact update when the coalescing deadline fires before inbox readiness is selected.
- Preserve current group and role ACL facts across distributed A2A admission, cancellation, streams and waiters. Keep first-message dedup scoped to the caller's immutable principal, and keep the original session owner in recovery metadata when an admin admits a follow-up. Background recovery settles retained work after access revocation without persisting memberships or replaying missing prompts.
- Fix conversation continuity after compaction (#2388). Model requests now include the stored summary before the retained conversation, without resurrecting archived turns or duplicating user messages after reload. Repeated compaction carries the prior summary forward. Workers skip re-logged copies of completed prompts by stable message ID and preserve new input arriving during compaction.
- Persist exact A2A task cancellation across replicas and recover abandoned tasks from a durable background registry without client traffic. Recovery preserves durable completion, otherwise closes or interrupts the original invocation without replay. Broker uncertainty retains unresolved work; worker lease renewal doesn't prevent A2A takeover. Cross-replica intermediate streaming and coordinated global retention remain separate work.
- Deliver A2A updates and blocking results through any replica using a durable one-event outbox and independent JetStream task readers. Each update commits its snapshot and cursor before publication; reconnects start with an authoritative snapshot, then contiguous updates. Retention gaps, broker failures and lag interrupt the reader instead of silently dropping deltas. Interrupted work isn't replayed. Global event/registry retention and production capacity calibration remain separate work.
- Add fixed runtime admission tickets and non-executable closure for coordinated frontends. Delayed prompt appends cannot move past a closed admission, and retries resolve the original identity without duplicate prompts. Deploy readers that understand the new `admission_closed` transcript entry before enabling writers.
- Fix an issue where waking sandboxes could be suspended by the idle watcher before becoming ready (#2405). The gateway now records activity before waking a sandbox and sends keep-alive activity updates every 60 seconds while waiting for readiness. If an idle scan suspends a sandbox during activation, the gateway re-wakes it up to two recovery times (three wake attempts total) or fails fast with an explanatory error instead of hanging for 30 minutes.
- Commands harnx runs in its sandbox now see `HARNX_IN_SANDBOX=1`, so a tool that would start a sandbox of its own can tell it is already inside one. The test runner uses it to give tests a lighter sandbox there, so agents can run harnx's test suite from their bash tool.
- `harnx-sandbox-run` now grants a path that is, or goes through, a symlink both as given and as it resolves, so it works by either name inside the sandbox. Before, only the resolved path was available on Linux. That also made `--no-defaults` fail on merged-/usr systems, where binaries reach their ELF interpreter through the `/lib64` symlink.
- Coordinate A2A admission across replicas with create-only first-message reservations, scoped context ownership and fixed runtime tickets. Retries retain the same context/task/prompt IDs, and foreground recovery closes or stops abandoned admission without replay. Task writes now use owner-checked context CAS, with durable terminal projections before context reuse. Background supervision, remote cancellation and intermediate event streaming remain separate work; drain legacy active turns and exclude mixed writers when upgrading.
- Fix the TUI transcript freezing mid-turn after a sub-agent was cancelled, for example by an invocation deadline, when only finished sub-agent rows kept appearing. Each session's live output is now fenced only by `Cancel` entries in its own log, so a cancelled child no longer hides live output from its parent or its siblings, an interrupted parent no longer hides it from later children, and switching sessions no longer carries the previous session's fence.

#### Bound A2A task events with 128 MiB Limits/DiscardNew storage and checkpoint-covered cleanup that preserves publication predecessors. Coordinate session deletion with global message reservations, recovery discovery, task events and the scoped lease; refuse unsettled work instead of losing pending publication.

Validate NATS stream policy at startup, enforce serialized authority/input/answer budgets, and export optional recovery diagnostics with `--metrics-addr`. Add real broker capacity, GC and backend/worker permission tests. Existing event streams need the documented drain and policy migration before startup; don't mix writers or automatically replay interrupted work.

#### Show full, keyboard-selectable URLs from Markdown tool bodies, tool results,

and subagent prompts and replies. Expose links in streamed assistant text before
and between tool calls, without waiting for the final reply. Extract result links
before preview truncation, including links added by custom result templates. Replace tool-body links on live
updates and keep subagent reply links ordered and deduplicated on repeated events.
Preserve tool-result detail pairing and match live link extraction when restoring
session history.

## 0.34.14 (2026-10-06)

### Fixes

#### Fix AG-UI session creation and following of unclaimed prompts.

JSON-RPC `session/prompt` now creates an absent session, matching the AG-UI run endpoint. Clients that choose their own session IDs can send their first prompt without creating the session separately.

Report admitted, unanswered prompts as running on other replicas before a worker claims them. Promptless AG-UI attachments now wait for the worker or durable completion, with a bounded lease-acquisition wait that reports an error instead of finishing an unclaimed run.

Keep retained prompts pending when their Error or Cancel entries are deleted, and hydrate completed replies before finishing remote attachments that observed a worker lease.

## 0.34.13 (2026-10-06)

### Features

- let agents read and record their session's metadata (#2301)

#### Add CLI, TUI, and stdio bridge commands to inspect tools and execute tools directly (#2251, #1045):

- CLI `harnx list tools [<pattern>]`, `harnx info tool <name>`, and `harnx call tool <name> <args-json>`, with `--json` output format and agent targeting via `-a` / `--agent`.
- TUI `.list tools [pattern]`, `.info tool <name>`, and `.call tool <name> <args-json>` dot-commands with autocompletion and background cancellation.
- Stdio bridge `harnx-mcp-bridge --call-tool <name> [--tool-args <json>]` standalone direct invocation with JSON output, pre-spawn argument validation, filter enforcement, and child process cleanup.
- Tool reservations for no-agent CLI commands, selecting tools without a default agent.
- Scoped operator direct invocation consent, auto-approving root confirmation requests while enforcing hook denials, argument mutations, schema validation, and isolated nested approvals.

#### Let agents read and record what their session is working on (#2296):

- Built-in `harnx_read_session_meta` and `harnx_write_session_meta` tools, available to agents that list them in `use_tools`. They return the session ID, agent, title and the repositories its tool calls observed, and read or change the session's properties: `github_owner_repo`, `git_branch`, `github_issue`, `github_pull_request`, `external_task_url`, `working_directory`, `web_session_url`, `labels`, and custom text properties. `user_id`, the user a session acts for, is read-only to agents.
- Each property carries an `inherit` flag, and sub-agent sessions start with the properties their parent marked inherited. `web_session_url` is never inherited.
- harnx-serve records a session's Web UI address when it sends the session a prompt, from `serve_public_url` (`HARNX_SERVE_PUBLIC_URL`, `harnx-serve --public-url`) or else from the request's `X-Forwarded-Host`, `X-Forwarded-Proto` and `Host` headers. A configured address replaces one harnx-serve inferred earlier; an address an agent set is kept.

### Fixes

- read session metadata from the stream leader (#2289)
- stop redelivering activations whose turn can't start (#2290)
- update assistant-ui (#2307)
- update dependency @assistant-ui/react-ag-ui to v0.0.63 (#2308)
- update dependency @assistant-ui/react-markdown to v0.14.18 (#2311)
- check changesets in CI and backfill skipped entries (#2325)
- Stop workers redelivering an activation forever when its turn can never start. A prompt with no durable run admission, such as one sent before run admissions existed, now fails its session on its second delivery with an error asking for the prompt to be sent again, instead of being retried about 80 times a minute. Every other failure before a turn starts, including freezing the run's limits and arming its deadline, now counts toward the ten-failure budget. A worker terminates an activation after 100 deliveries instead of deferring it again, so activations for a session that stays busy no longer live for days. Workers also give the activation consumers `max_deliver` 200 and a backoff, updating consumers that earlier versions created with no limit. Activations already delivered more than 200 times when a worker updates the consumer are never delivered again and get no error; remove them with `nats stream rmm`. A failed attempt no longer leaves a listener subscribed to the session's control subject.
- Stop tool calls and their recovery from scanning the whole tool invocation journal. Recovering a call after a worker restart or an interrupt listed every key in the `harnx_tool_invocations` bucket, for every session, and then read the session's rows, so replay and wind-up got slower as the cluster's history grew. Journal rows are now keyed by session, tool round, tool-call id and wire call id, and a lookup lists only the round or the call it needs. Workers also open the journal once per tool provider rather than for every call, replay and failed call's partial-result read, and an activation with no unanswered tool calls no longer opens it at all. A tool with no parent session can now record a checkpoint; it used to fail with "durable tool invocation missing" (#2244). Rows written before this release are no longer read: a turn that was interrupted or orphaned before the upgrade recovers as if its calls were never journaled, so its calls get interrupted-call results or, for read-only and idempotent tools, run again, and deleting its session still deletes those rows.
- Fix sub-agent calls failing with `prompt admission missing after reservation` or `prompt has no admission` on a replicated NATS cluster. A frontend wrote a prompt's admission to the session metadata bucket and read it straight back with a direct get, which a follower answers from whatever it has applied so far. The worker it then activated read the same records the same way, so it could also terminate the activation as metadata-less or refuse the prompt for having no durable run admission. Every read of a session metadata key, including the confirmation after an ambiguous write and the session activity that attachments update, now goes to the stream leader. Existing buckets with direct get enabled are covered without changing their configuration.
- Stop workers reading the calling session's whole transcript before every NATS tool call. To journal a call, the worker looked up the sequence of the `ToolCalls` entry that made it by loading that transcript, one JetStream request per entry, so each call from a long session paid for a full read; on a bench replaying staging load those reads took 7.9% of worker CPU. The worker now hands down the sequence it got when it appended the entry, or, for a round resumed after approval or a worker restart, the one it read to resume it. Calls an operator runs directly, such as with `harnx call tool`, no longer read the transcript either.

## 0.34.12 (2026-10-03)

### Features

- Validate the MCP server's selected NATS cluster at startup and share local worker routing across connections. Explicit cluster selection overrides frontend environment routing for reservations, discovery, and calls; an explicit config directory also reaches the local child worker.
- Add a connection-local MCP handler that lazily reserves tools, advertises only selected provider-backed declarations, and routes calls through the same package-aware snapshot. Refresh catalogs after reservation recovery, preserve MCP text and media results, and cancel outstanding calls before releasing a connection's reservation.
- Serve selected harnx tools over MCP stdio and stateful Streamable HTTP at `/mcp`. Give each HTTP session its own backing harnx session, cancel pending calls on EOF, DELETE, or inactivity expiry, and stop reservation renewal before release. HTTP retains rmcp's five-minute inactivity timeout and requires a stateful MCP protocol version (2025-11-25 or earlier).
- Add finite numeric run-limit configuration with a 24-hour fallback, checked deadline resolution, and immutable run/invocation metadata storage. Omitted, null, zero and negative values inherit policy; positive values choose finite allowances. Replay reuses saved admission times and deadlines; worker enforcement is separate.
- Added a reusable frontend tool reservation handle with durable caller sessions, automatic renewal and worker failover, scope-change notifications, and connection cleanup. Tool provider discovery now follows the caller's selected NATS cluster.
- Add worker-side tool reservations over NATS. Clients can start and hold selected tool servers without running a model turn, renew the reservation, and release it on disconnect. Abandoned reservations expire automatically.

#### Delegation tools use worker-owned wall-clock deadlines. Independent CLI token budgets and accounting remain.

Delegation tools publish target policy resolved by the worker, including package patches. Omitted, null, zero or negative `timeout_secs` inherits target policy; a positive integer chooses a finite local allowance, and inherited deadlines can shorten it. Worker timeout results include scope, frozen deadline and run/invocation IDs, bounded public progress and artifact references, and scope-specific continuation hints. The finite global fallback is 86,400 seconds (24 hours); strings and deadline-disable values are not supported.

External MCP requests receive a durable outer run scope before tool dispatch. Exported agent calls inherit that scope while keeping worker target policy authoritative; connection reservations and cached tool catalogs do not renew or share execution deadlines.

### Fixes

- update dependency @ag-ui/client to v1.0.1 (#2276)
- keep NATS round trips out of the config lock (#2274)
- read the invocation journal from the stream leader (#2282)
- Fix the TUI staying busy forever after a session was compacted. Compaction writes the messages it keeps to the log again, and the TUI, the front ends' pending-prompt activation and the web follower read the newest of those copies as a prompt no turn had answered yet. They now skip messages compaction re-logged. The web UI also clears an automatic compaction's spinner when the run ends, in case its completion event was lost.
- Fix tool servers failing new tool calls with `tool invocation recovery: replay has no durable invocation` or `key already exists: wrong last revision` on a replicated NATS cluster. The server read the tool invocation journal with direct gets, which a follower answers from whatever it has applied so far, so a read could miss the row the worker wrote just before dispatching the call. Tool servers and workers now read journal rows, and list a session's rows, from the stream leader, and refuse a listing while the stream has no leader. Existing journal buckets with direct get enabled are covered without changing their configuration.
- Keep the latest inherited run scope when nested macros return, so later steps can't escape a shorter nested deadline. Reject expired macro steps before polling a ready dot-command. Add real NATS coverage for macro root persistence, nested continuation lineage, frozen configuration, finite default behavior and timeout aborts.
- Create an empty transcript for tool reservation backing sessions so agents called through MCP can persist parent progress before any prompt has run. Add real-worker MCP integration tests for stdio, HTTP protocol negotiation, caller identity, agent continuation, and package naming.
- Store plan issue metadata in NATS: `github_issue` identifies a GitHub issue alongside `github_owner_repo`, and `external_task_url` links to a task in any issue tracker. Both fields support creation and existing-plan updates and appear in `get_plan` and `list_plans`. Legacy `parent_issue` records and callers remain readable through an alias. Omitted, null, zero issue numbers, and blank URL updates preserve existing metadata. Task URLs are validated as absolute HTTP/HTTPS URLs without fetching; no tracker synchronization is performed.
- Fix workers that stopped serving `/healthz` and processing sessions until restarted. A session title write held the session's config lock across a NATS metadata update while the end-of-turn maintenance wait blocked a Tokio worker on the same lock, which left nothing polling for the NATS reply. Titles, `.set` overrides, `.model` and compaction now write to NATS without holding the config lock, polling loops no longer block on it, and a contended config lock now waits without tying up a Tokio worker.

## 0.34.11 (2026-10-01)

### Features

- stop a model that streams the same text over and over (#2223)
- return partial results from failed tool calls (#2245)
- Stop a model that streams the same text over and over. When the answer or the reasoning ends in at least 2,000 characters of one repeated piece of text, harnx stops the response, retries once with a note telling the model what happened, then tries the next fallback model, and finally ends the turn with a `repetition` stop (`source` `answer` or `thinking`). Turn it off with `loop_detection.output`. `harnx dump session --check-loop-detection` now also reports repeated replies.
- A tool call that does not succeed now returns what its tool had recorded so far under `partial_result`, whether it failed, lost its tool server, timed out, was interrupted or was replayed after a restart. Sub-agent calls use this to report their child session instead of appending a `SubAgentStarted` entry to the parent's transcript. That append re-read the whole parent transcript on every conflict between sibling sub-agents, which made sub-agent fan-out from long transcripts expensive. Interfaces learn about a running child from its progress snapshots, which now start as soon as the child is bound and name the parent's tool call. harnx-serve no longer emits the `sub_agent_started` AG-UI custom event, so third-party AG-UI clients that consumed it should use `sub_agent_progress` instead.
- Serve NATS-backed `cid:` media and plan URLs from the Web UI server with safe download and cache headers, and open plan or text links in an in-app document viewer.
- Read session metadata, activity, and unread state in one NATS snapshot instead of fetching each session separately. Add optional `limit` and opaque `cursor` pagination to `GET /v1/agents/:agent/sessions`; requests without pagination keep the existing JSON array response. Update the web UI to load sessions incrementally with on-demand loading and pagination controls.

### Fixes

- expose session-owned plan creation to planners (#2221)
- send lossless tool schemas and use OpenAI strict mode (#2267)
- Compile each `use_tools` selector once per tool-selection pass instead of once for every selector and tool pair. Workers were rebuilding the same glob regexes on every model request and tool round, which took most of their CPU once many agents and tool servers were registered.
- Fix TUI agent selection so bare default-cluster names and explicit remote names select remote agents instead of local or built-in agents. Reuse async assistant discovery for TUI and CLI listings.
- Update shipped agents to use GPT-6.1 Sol and Claude Sonnet 5.5. Add GPT-6.1 Sol request patches and high/max reasoning aliases to the model catalog.

#### GPT models on the Responses API (`openai` and `codex` clients) no longer fill optional tool parameters with placeholder values such as `""` or `0`. Each tool is now sent in strict mode: every property is listed as required, and optional ones also accept `null`. harnx removes those `null`s before the tool runs. Strict mode needs a schema it can express, so a tool that takes a free-form map, such as `bash_exec`'s `env` or the fetch tools' `headers`, is sent with `strict: false` and its schema unchanged.

Tool schemas now reach providers as the tool declared them. Before, harnx removed `null` from `type` lists and dropped `$ref`, `additionalProperties` and number bounds. That left `update_plan`'s `tasks` and `replace_in_content` with no visible fields. Local `$ref`s are inlined when a tool registers. Gemini now gets the full schema too, through `parametersJsonSchema` rather than the reduced subset `parameters` accepts.

When any model sends `null` for an optional parameter whose schema does not allow it, the parameter is treated as omitted.

The plans tools also accept placeholders when a model sends them anyway. A blank optional string, or `parent_issue: 0`, counts as omitted. `add_plan` no longer fails when a model sends both `body` and `content` with one of them empty. One consequence is that a blank string no longer clears a plan, task or note field. The `add_plan` schema now shows only `content` and the `update_plan` schema only `replace_content`. The synonyms `body` and `content` are still accepted.

## 0.34.10 (2026-09-30)

### Fixes

- download the docker job's archives in one retried call (#2212)

## 0.34.9 (2026-09-30)

### Features

- stop agents that keep repeating the same tool call (#2204)
- Stop publishing 32-bit Windows (`i686-pc-windows-msvc`) release binaries. 64-bit Windows on x86_64 and ARM is still covered; 32-bit Windows users can build from source.
- Stop publishing Intel macOS (`x86_64-apple-darwin`) release binaries. Apple silicon Macs are still covered by the `aarch64-apple-darwin` archives; Intel Mac users can build from source.
- Stop agents that keep repeating the same tool call. The 2nd to 4th identical call with an identical result within 10 minutes gets a note, the 5th is refused, and a model that keeps asking has its turn ended with a `repetition` stop, which parent agents and CLI one-shots receive as a termination. A repetition-stopped one-shot exits with code 2 and prints the termination JSON on stderr, like a token-budget stop. Configure with `loop_detection.tool_calls` or `HARNX_LOOP_DETECTION`. `harnx dump session --check-loop-detection` replays a stored session through the same rules. `time_wait` and `time_wait_until` now report their start and end times, and `bash_wait` reports how long a still-running process has been running.
- Open `cid:` plan and text links in the TUI, with document history and link navigation. Open image and binary attachments in their system application.

### Fixes

- Keep claimed NATS worker activations alive with progress acknowledgements, admit independent sessions concurrently, preserve immediate durable turn failures, back off busy activations before expensive preflight reads, terminate repeated pre-turn infrastructure failures after recording an error, and make the worker-claim timeout configurable. The claim timeout is set with `nats_lease_acquisition_timeout_secs` or `HARNX_NATS_LEASE_ACQUISITION_TIMEOUT_SECS` (default `60`). The env var takes a whole number of seconds greater than zero; a malformed, fractional, negative or zero value fails startup with `HARNX_NATS_LEASE_ACQUISITION_TIMEOUT_SECS must be a positive integer`.
- Link x86_64 Windows builds with `rust-lld` instead of MSVC's `link.exe`, which shortens Windows build times.

## 0.34.8 (2026-09-30)

### Features

- Add `harnx dump attachment` and `harnx open attachment` for NATS-backed `cid:` URLs.
- Show canonical attachment URLs beside externalized media and upload blobs before the next tool round.
- Store plans in NATS JetStream KV and identify plans, tasks, notes, and dependencies with canonical `cid:plan:` URLs.
- Allow sub-agent prompts to include canonical `cid:` attachments, with image media sent as image parts and text or plan references added to the prompt.
- Add name override options to native tool servers so multiple instances of one toolset can register in the same NATS scope without sharing subjects or queue groups.

### Fixes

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

#### fix(k8s-sandbox-tools): stop idle-watcher disconnect from recursing into itself

`harnx-k8s-sandbox-tools` aborted with a Tokio worker stack overflow about 15 minutes after a replica took the idle-watcher lease (#2177). After suspending idle sandboxes, the leader disconnects their MCP sessions through `SessionDisconnect for Arc<dyn McpCaller>`, whose body called `self.disconnect(..)`. Method resolution picked the same `SessionDisconnect` impl instead of `McpCaller::disconnect`, so the first disconnect recursed until the stack ran out. The adapter now calls the inner caller explicitly.

## 0.34.7 (2026-09-28)

### Features

- drive session status from AG-UI events and remove polling (#2125)
- Route negotiated NATS tool progress to live tool-call updates and add filesystem read, search, find, and edit progress metadata. Addresses #2096.
- Add capability-gated, bounded live progress updates and final progress snapshots to native toolsets for #2096.
- Add terminal agent status signaling via OSC escape sequences (OSC 9999 JSON for Orca and OSC 9;4 progress for kitty/JetBrains).

#### Add `session/resume` and `session/close` support to ACP server.

`session/resume` validates session ownership and establishes in-memory context
without replaying history updates. Useful when clients already know session state
and just need to reestablish context for subsequent prompts.

`session/close` removes session context while preserving durable history. Active
turns are cancelled, but transcripts, metadata, and listing visibility remain
intact. Close is idempotent — unknown or already-closed sessions succeed.

Both capabilities are now advertised in `initialize` responses:
- `sessionCapabilities.resume`
- `sessionCapabilities.close`

### Fixes

- support Claude Opus 5.5 requests and effort levels (#2132)
- update assistant-ui (#2141)
- update dependency @assistant-ui/react-markdown to v0.14.17 (#2144)
- update dependency @assistant-ui/react-ag-ui to v0.0.62 (#2143)
- include harnx-mcp-remote in release artifacts (#2156)
- Update ACP session handoff guidance to target-agent server switching and document session deletion tracking (#1346, #2129).
- Replace silent prompt-content dropping in ACP server with ordered conversion of text resources and resource links, and explicit errors for unsupported content (#1346).
- Publish ACP v1 support matrix and document follow-up tracking for image prompts and session deletion (#1346, #2129, #2135).
- Include `harnx-mcp-remote` in platform release archives and the all-in-one Docker image.
- Prevent a NATS server-required TLS upgrade from panicking when both rustls crypto providers are linked and no process default is installed.
- Send the required output limit for Claude Opus 5.5 and provide adaptive xhigh and max effort variants.
- Allow frontends configured only with remote agents to start without a local model, and report a clear error if a local agent runs without one. Fixes #2115.
- End AG-UI runs with `RUN_ERROR` when a turn task panics, no worker claims an activation within 60 seconds, or a remote worker disappears before recording completion.
- Add `tool_update` SSE custom event for live tool progress. Emits `ToolEvent::Update` fields (title, status, kind, locations, usage, markdown) so web clients can apply in-place updates to tool call cards. Part of Phase 5b (#2096).
- Drive Web UI sub-agent row status and foreground cancellation resolution from AG-UI lifecycle and control events.
- Establish session context on ACP `session/load` and rehydrate handoff deactivation state (#1346).
- Advertise and implement pinned-agent `session/list` in ACP server (#1346).
- Apply `ToolEvent::Update` in-place to active `ToolCall` rows in the TUI transcript, rendering live title, status, kind icon, locations, and refined markdown without detached `StatusLine` emissions. Addresses #2096.

#### CLI streamed tool progress notices

Handle `ToolEvent::Update` in the CLI event sink to print concise, dimmed notices when a tool's title changes during execution. Updates are rate-limited (max once every 2 seconds) and deduplicated to prevent terminal flooding. Quiet for tools that don't emit updates. Existing completion and error behavior is preserved.

Closes #2096

#### Complete static ToolKind declarations for remaining native toolsets (#2096)

Extends the static tool kind declarations to the remaining native toolsets:

- exa: web_search_exa -> Search, web_fetch_exa -> Fetch
- k8s-sandbox: connect -> Execute, status -> Read, release -> Delete
- subagent: session_new -> Other, session_prompt -> Execute, session_load -> Read, session_cancel -> Delete

Each toolset now has unit tests asserting `tool.kind()` for all declared specs.

#### Remove hardcoded emoji prefixes from tool call templates (#2151)

ToolKind icons now provide categorization presentation in Web and TUI, so emoji prefixes are no longer needed in templates.

#### Project subagent progress into the shared tool-call update path for ACP and Web clients.

- ACP: `TurnEvent::SubAgentProgress` now emits `ToolCallUpdate` with title containing child session title and compact usage (e.g., "atlas — Analyzing code (100→50)").
- ACP: Usage structured under namespaced `_meta` (`harnx:usage`).
- ACP: Rich internal states (`Cancelling`, `Unconfirmed`) preserved as `InProgress`; `Cancelled` maps to `Failed`.
- Web: Subagent progress now emits both legacy `sub_agent_progress` and projected `tool_update` events for incremental client migration.

The `invocation_id` field correlates to the parent tool call. The `SubagentProgressReporter` behavior and its 10-second polling cadence remain unchanged.

Addresses #2096.

#### Add static tool kind declarations for better tool categorization (#2096)

Tools now declare their categorization (Read, Edit, Search, Execute, Fetch, etc.)
statically via `ToolSpec::with_kind()` at registration time. This kind is carried
through to `ToolEvent::Started` for presentation in UI surfaces.

Changes:
- `ToolSpec::with_kind()` and `ToolSpec::kind()` for declaring/retrieving kind in meta
- `ToolDeclaration.kind` field to carry the declared kind
- `ToolKind` implements `From<ToolProgressKind>` for clean conversion
- Emit declared kind in `ToolEvent::Started` instead of hardcoded `Other`
- Native toolsets declare appropriate kinds:
  - fs: Read/Edit/Search kind based on tool operation
  - bash: Execute kind for all tools
  - grep: Search kind
  - fetch: Fetch kind
  - plans: Read/Edit/Delete based on operation prefix
  - time: Other kind

## 0.34.6 (2026-09-25)

### Features

- Add capability-gated ACP `session/load` support for ordered, read-only replay of agent- and cluster-scoped durable NATS transcripts.
- Improve TUI tool confirmation with full YAML/template arguments, scrolling, explicit approve/reject/interrupt controls, and optional messages delivered after the tool result.

#### Add foundation contract for tool live updates (issue #2096)

**Phase 1 — Update contract**

Extends `ToolEvent::Update` with optional fields for progressive status:
- `title`: concise activity label (distinct from `markdown` body content)
- `kind`: dynamic `ToolKind` refinement during execution
- `locations`: affected file/location snapshots (replace semantics)
- `usage`: per-call display usage snapshot (replaces, not sums)

All new fields have `#[serde(default, skip_serializing_if = "Option::is_none")]` for backward compatibility.

**New types in `harnx-core/src/tool.rs`:**
- `ToolUpdatePatch`: patch payload mirroring Update fields, all optional
- `ToolProgress` trait: object-safe progress sink with `fn update(&self, patch)`
- `NoopToolProgress`: no-op implementation
- `ToolDisplayState`: reducer implementing patch-merge semantics
- `ToolProvider::call_tool_with_progress`: new method with default delegation to `call_tool_with_id`

**Patch semantics:**
- `None`/omitted = unchanged
- `Some(vec![])` for collections = clear
- Collections replace (never append)
- Usage snapshots replace (never summed)
- Patches cannot set terminal status (Completed/Failed)

No behavior change — this establishes types and traits only. Engine dispatch, rendering, and ACP mapping come in subsequent phases.

### Fixes

- format tool calls in session dumps (#2100)
- install rustls crypto provider before startup TLS (#2105)
- Render tool arguments and configured call/result templates in text session dumps, and keep tool events on separate lines from model prose.

#### fix(k8s-sandbox-tools): install rustls crypto provider before startup TLS

`harnx-k8s-sandbox-tools` panicked on startup with "Could not automatically determine the process-level CryptoProvider": its dependency graph links both `ring` (via async-nats) and `aws-lc-rs` (via the AWS SDK's hyper-rustls stack that `kube` uses), and nothing installed a process default. `kube::Client::try_default` and `reqwest::Client` both build TLS through `rustls::ClientConfig::builder()`, which then can't pick a provider. Pin `ring` as the process default at the top of `main()`, matching the NATS TLS path in `harnx-nats-common`.

#### Wire in-process tool progress updates for live status reporting:

- Add `emit_tool_update_fn` callback to `ToolEvalContext` for progress events
- Implement `RuntimeToolProgress` with 250ms coalescing and terminal ordering
- Call `provider.call_tool_with_progress` instead of `call_tool_with_id`
- Generate stable UUID tool-call IDs if the model doesn't supply one
- Update ACP mapper to preserve `None` status and map `title`/`kind`/`locations`
- Store per-call usage in namespaced `_meta.harnx:usage`

Implements Phase 2 of the tool live updates design (#2096).
Non-emitting tools continue to work unchanged via default implementation.

## 0.34.5 (2026-09-25)

### Features

- add native harnx-exa-tools server for Exa web search (#2079)
- Report committed session handoffs to ACP clients with target-opening instructions and reject later prompts to the inactive source session. ACP clients do not auto-follow handoffs yet.
- Bridge harnx tool confirmation prompts to ACP clients with per-turn allow and reject choices.

### Fixes

- Stream ACP tool calls, tool results, notices, and flagged model errors to IDE clients, and accept IDE-injected MCP server entries when creating sessions.
- Update the example agents to use Claude Opus 5.5 and GPT-6 Sol and Luna while retaining GPT-5.6 Terra. Make Opus 5.5 Atlas's primary model and retain Gemini 3.8 Flash as its first fallback.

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

## 0.34.4 (2026-09-24)

### Features

- Add NATS-backed ACP prompt turns with ordered streaming and cancellation.

### Fixes

- speed up macOS binary builds (#2081)
- Build macOS release binaries on native runners with ThinLTO to reduce release times.

## 0.34.3 (2026-09-24)

### Fixes

- limit Linux ARM build resource use (#2077)
- Reduce resource pressure when building Linux ARM release archives.

#### fix(tui): mark sessions read when exiting with Ctrl+D

Idle Ctrl+D now clears durable unread state even when the TUI's cached unread flag hasn't received the latest NATS invalidation yet.

## 0.34.2 (2026-09-23)

### Fixes

- restore Windows x86 and Web UI assets (#2073)
- Fix the 32-bit Windows release build and Web UI asset packaging checks.

## 0.34.1 (2026-09-23)

### Fixes

- support Agent Sandbox v1 APIs (#2067)
- Use the Agent Sandbox v1beta1 APIs, warm pool claims, and operating mode lifecycle so the Kubernetes sandbox gateway works with Agent Sandbox v1 releases.

## 0.34.0 (2026-09-22)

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
- Replace filesystem roots and per-tool extra path flags with shared explicit allow paths and opt-in batches. Existing tool-server YAML and sandbox-run invocations must migrate to the new flags and environment variables.
- **Breaking:** `HARNX_INSTANCE_ID` is renamed to `HARNX_SERVER_SCOPE`; the old name is no longer read at all. If you set `HARNX_INSTANCE_ID` by hand anywhere (a deployment manifest, a wrapper script, an independently deployed tool/hook server pod), rename it to `HARNX_SERVER_SCOPE`. What happens if you don't depends on the process: `harnx-toolset-server`, `harnx-hookset-server`, `harnx-mcp-bridge`, and a worker run without `--manage-servers` all fail to start, since none of them ever fell back to minting a scope of their own. A worker run *with* `--manage-servers` is unaffected either way — it always mints its own scope for the tool/hook servers it launches and never reads this variable. It is set automatically in normal use; set it explicitly only when deploying tool or hook servers independently of a worker.

#### Local runs no longer fail with "local worker did not publish readiness within 15s" when a tool server is slow or misconfigured. The worker announces readiness before it starts tool servers, hooks and sub-agent toolsets, and the front-end now waits with backoff and a progress notice instead of a fixed deadline. Worker, tool-server and hook-server output is captured to `harnx_worker.log` in the state dir so a server that dies during startup explains itself.

Hook servers take their command as trailing arguments after `--` and run it directly instead of through a shell, matching what the hooks guide already documented. A hook that needs pipes, redirection or variable expansion asks for a shell explicitly: `-- sh -c '...'`.

#### Standardize MCP Streamable HTTP options across the `time`, `bash`, `fs`, `grep`, and `plans` tool servers. Each server now accepts `--mcp-http`, `--host`, and `--port`, with documented default ports. The plans server no longer accepts `--http`, which is a breaking change for users of that flag.

The MCP adapter now reports unknown tools as JSON-RPC `-32602 invalid_params` instead of `method_not_found`.

#### feat(nats): migrate sub-agent delegation to NATS agent sessions and remove ACP.

Sub-agents now run as standard NATS agent sessions via worker-hosted toolsets rather than stdio ACP child processes. Agents are defined exclusively by `agents/*.md` files (Markdown system prompt with YAML front matter).

Key changes:
- ACP (Agent Client Protocol) and `acp_servers/*.yaml` configuration have been removed.
- For every configured agent, the worker automatically registers four NATS tools: `{agent}_session_new`, `{agent}_session_prompt`, `{agent}_session_load`, and `{agent}_session_cancel`.
- Tool responses for `{agent}_session_new` and `{agent}_session_prompt` include a structured `{ agent, session_id }` marker (`sub_agent`), and an early `SubAgentStarted` event is published on the parent session stream (`sessions.{parent_id}.events`) so user interfaces can attach to `sessions.{session_id}.events` for real-time live event streaming.
- Sub-agent turns route via standard NATS JetStream WorkQueue subjects and acquire distributed KV locks, enabling worker-agnostic execution in multi-worker deployments.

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
- Add per-invocation timeout and token budget controls (`--timeout-secs`, `--token-budget`) to CLI one-shot prompts and sub-agent tool calls (`{agent}_session_prompt`). The two limits end the turn differently: a timeout interrupts it with a durable `Cancel`, while an exhausted token budget is caught worker-side at a round boundary and ends the turn with an error. Either way the invocation returns a synthesized explanation alongside machine-readable termination details, leaving the session consistent for same-session retries. Interactive TUI and Web UI paths remain unbounded by design.
- Let foreground bash commands and command templates run for 24 hours by default, accept a per-call timeout override with zero meaning unlimited, and terminate cleanly when cancelled.
- Add embedded jaq expressions to the generic hook server, use them for concise tool-confirmation examples, and require approval before Daedalus hands a plan to Atlas.
- Add an explicit `prompt` CLI subcommand and require `--` before root-level prompt text, provide sober one-shot output with a `--final-only` mode, and always show the generated session resume command after standard one-shot runs.
- Add bounded Kubernetes and sandbox MCP waits, cancellation-aware lifecycle polling, jittered retry policy, and categorized gateway metrics.
- Add opt-in --healthz-addr flag exposing a /healthz readiness endpoint across the 15 supported long-running server binaries.
- Run configured hooks fully over NATS. Adds a generic `harnx-claude-compatible-hook-server` that runs `claude-command` and `claude-command-persistent` hooks over NATS, a native NATS hook mode for `harnx-proxy-auth`, a `hooks:` field on tool-server configs, and a worker-side supervisor that launches configured hooks scoped by where they're defined (global, tool-server, or agent). NATS now dispatches lifecycle, prompt, stop, and tool-use events that have runtime call sites; `InstructionsLoaded` and `CwdChanged` are supported by the protocol but aren't fired by the runtime yet. PreToolUse context injection and Ask approvals work over NATS. The inline dispatch path remains as a fallback for now.
- Add a native Kubernetes Agent Sandbox gateway with ambient per-session routing and inherited sub-agent context.
- Add a `provider` label to the `harnx_llm_tokens_total` and `harnx_llm_cost_dollars` metrics carrying the canonical backend kind (`openai`, `claude`, `bedrock`, `openai-compatible`, …), resolved from the selected model's configured client. The existing `client` label is unchanged; `provider` is additive and empty (`""`) when the client cannot be resolved. Note for dashboard operators: adding a label starts new Prometheus time series, so series that existed before the upgrade stop updating; queries that don't group by `provider` are unaffected.
- Interruption is now one durable `Cancel` entry in the session log. Ctrl+C returns control as soon as that append is acknowledged; workers watch their own session stream, abort model and tool calls, and cancel running tools, hooks and sub-agents through the tool protocol. Interrupted tool calls get placeholder results and a runtime note so the model knows why they ended. The execution-control KV bucket (`harnx_execution_control`) is no longer used and can be deleted; the "unconfirmed cancellation" and "resume anyway" flows and the `--resume-anyway` flag are removed. Tool protocol is v5: deploy workers, tool servers, hook servers and frontends together.
- `harnx-mcp-bridge --list-tools -- <command>` starts a wrapped MCP server, prints the tools it advertises, and exits without touching NATS. Reaching the listing proves the child spawns, completes the MCP handshake and answers `tools/list`; when it does not, the error distinguishes a child that failed to spawn, one that died during startup, and one that never finished the handshake — three cases a registration timeout in the worker cannot tell apart. `--name` is now only required when actually serving over NATS.
- feat(nats): add instance-scoped Core NATS tool invocation and the `harnx-time-tools` pilot. NATS tools coexist with existing stdio tools during migration, and configured tool and sub-agent children now inherit local broker credentials by design. References #1224.
- Make the shared-local-nats-server front-end/back-end split the only local execution path. TUI, one-shot CLI, serve, and ACP sessions now run every local turn front-end → NATS → worker; the old in-process local path is removed. This architectural change enables future work on tool servers and sub-agents over NATS (Phase 2). References issue #1224.
- feat(nats): add `harnx-mcp-bridge`, a generic MCP→NATS bridge that wraps any stdio MCP server and re-exposes its tools over NATS. Migrate the `plans` tool server to run over NATS via the bridge; the `harnx-plans-tools` binary still works standalone as an MCP server (`--mcp-stdio`) for external MCP clients. References #1224.
- feat(nats): migrate roots-free MCP servers (`context7`, `exa`, `fetch`, `grep`, `plans-github`, `wet`, `dev`) to run over NATS via `harnx-mcp-bridge`. Their configurations move from `mcp_servers/` to `tool_servers/`; `fs` and `bash` remain stdio pending roots support. References #1224.
- Tool and hook server registrations now expire: the registry and expectations buckets carry a 90s TTL (three refresh intervals), so a registration can no longer outlive the process that published it and grow the bucket without bound. Servers also deregister themselves on graceful shutdown, including SIGTERM/Ctrl+C — independently deployed tool/hook server pods have no parent supervisor to clean up after them, and Kubernetes terminates pods with SIGTERM. Without the SIGTERM wiring, a terminated pod's registration would keep being routed to until the TTL expired.
- NATS cluster config accepts `replicas` to set the JetStream replica count for buckets harnx creates: the tool/hook registries (including the hook expectations bucket), session leases (`harnx_leases`), and the session index (`harnx_sessions`). Buckets created before `replicas` was set (or before it was raised) now get their live replica count reconciled up to match, alongside the existing TTL reconcile; a reconcile that a cluster can't satisfy is logged and skipped rather than stopping harnx from starting. Reconcile only ever raises a bucket's replica count, never lowers it, since a caller that doesn't know the cluster's actual configured value could otherwise silently downgrade an already-correctly-replicated bucket. A brand-new bucket requested with a replica count the cluster can't provide still fails to create, by design — this only changed the fix-in-place path for buckets that already exist.
- Tool and hook servers accept TLS settings for their NATS connection.
- feat(nats): declare NATS tool servers in `tool_servers/*.yaml` across user and package configuration directories instead of using a hardcoded server list. Tool servers are lazy-spawned based on the active agent's `use_tools` patterns, and a missing or crashing server emits a UI warning while worker execution continues. The `time` tool now ships as `harnx-time-tools` under `tool_servers/`. References #1224.
- Add OpenTelemetry distributed tracing. Set `OTEL_EXPORTER_OTLP_ENDPOINT` to export OTLP traces covering agent turns, LLM calls with token count attributes, and cross-process tool calls; off by default.
- Add opt-in Prometheus /metrics endpoint via --metrics-addr.
- Make agent handoffs durably activate independent target sessions and restore fullscreen TUI monitoring for nested sub-agent transcripts.
- Remove the direct MCP integration path. External MCP servers are now added only as `tool_servers/` entries that run through `harnx-mcp-bridge`; the old top-level `mcp_servers/` config directory, `McpManager`, and the `harnx-mcp` crate are gone. Existing `mcp_servers/*.yaml` files are no longer loaded — declare external stdio MCP servers as `tool_servers/*.yaml` launching `harnx-mcp-bridge` instead (see the configuration guide). Tool call/result templates (`_meta.call_template`/`_meta.result_template`) are preserved for bridged tools.
- Remove hook config fields `type`, `event`, `matcher`, and `timeout`. Hooks now use a command-only model: the `command` field specifies a hook server binary (e.g., `harnx-claude-compatible-hook-server --event <E> --matcher <M> [--persistent] -- <child>` for generic hooks, or `harnx-proxy-auth ...` for native hooks that self-declare their event/matcher).
- Remove inline runtime hook dispatch so hooks run fully over NATS. Delete the `harnx-mcp-hooks-proxy` crate and launch bash proxy-auth injection as a co-located NATS hook.
- Session garbage collection moved from the `harnx` CLI into the worker daemon, so headless `harnx-serve` + `harnx-worker` deployments now collect expired sessions; workers log a warning when retention (`cleanup_remote_sessions_days`) is unset.
- Add YAML-defined shell command templates with typed input schemas and sandboxed execution for harnx-bash-tools.
- Give every frontend its own supervised local worker while preserving the shared local NATS broker, session history, events, and session leases. Local activations now target the owning frontend's worker, including nested sub-agents, and `harnx-worker` replaces `--cluster __local__` with the frontend-managed `--session-scope __local__` mode. Worker diagnostics now also require `--session-scope __local__` instead of a configured `--cluster`.
- Show per-invocation sub-agent progress, token and tool metrics, elapsed time, and CLI proof-of-life status across the TUI, Web UI, and one-shot CLI.
- Session titles now regenerate during the tool-call loop in addition to turn end, triggered by token growth (`title_update_threshold`) or an optional time interval (`title_update_interval_secs`). The title agent also sees the current turn's in-progress thinking and tool calls.
- Show elapsed time for running tool calls that exceed 5s across TUI, Web UI, and CLI, while suppressing the timer for sub-agent launcher calls.
- Track tool-observed repository and branch context across local and remote sessions, and use it to rank and enrich interactive session picker rows without exposing worker paths.
- Add a responsive full-width TUI exit tray that shows the outcome of an interrupt and exits once it is accepted, holding on a static state with a retry when the request fails. Add direct cancellation controls for a selected child session, and carry an interrupt through tools, hooks and nested sub-agents.
- Prompt before quitting the TUI while the agent is still working. Ctrl+D, `.exit`, and picker exits now open a confirmation modal when a turn is in flight: Ctrl+D exits without interrupting (work continues or resumes on reopen), Ctrl+C durably interrupts the session and then exits, and Esc stays. The modal copy reflects how the session runs (remote, local worker owned by this client, or owned by another client). Ctrl+C waits for the interrupt to be durably accepted before shutting down, so the interrupt can't be lost to the local worker being torn down. If the interrupt fails to land, the TUI says so and leaves the choice to you — Ctrl+C retries, Ctrl+D exits anyway, Esc returns to the editor — and an exit that leaves a failed interrupt behind prints a warning to stderr. Idle exit is unchanged.
- Allow `harnx-serve` to read its web asset directory from `HARNX_WEB_ASSETS` and warn at startup when the resolved directory has no `index.html`.
- `harnx-worker --session-scope __local__ --diagnose` starts this configuration's tool servers, reports which ones registered and how many tools each advertises, and exits without serving sessions. It applies the same selection and startup the worker uses, so it shows what a real run would do — including servers pulled in from packages the active agent cannot use — without racing a front-end that exits after its turn.
- `harnx-worker` takes `--manage-servers` to launch its own tool and hook servers. Without it, the worker discovers independently deployed servers under `HARNX_SERVER_SCOPE`.

#### Restore Bedrock coverage in the weekly `models.yaml` refresh, and move the

reasoning-heavy package agents onto Kimi K3 as their Bedrock fallback.

The updater recognised only LiteLLM's `bedrock` provider tag, but most of the
live Bedrock catalog is tagged `bedrock_converse` — the very API the Bedrock
client calls. A second filter then admitted only `us.`, `zai.` and `minimax.`
model ids. Between them the refresh yielded 18 legacy models, so every Bedrock
entry the packages actually select had been added by hand and its price frozen
ever since. Selecting on id shape rather than on a list of known vendors brings
the count to 117 and picks up Qwen3, Kimi K2.5, GLM 4.7, DeepSeek V3.2,
Nemotron, gpt-oss and the Claude 5 family on Bedrock. Capability flags that a
curated entry asserted and LiteLLM omits, such as vision on Llama 4, now
survive a refresh rather than silently switching off.

Two figures the registry states and the AWS model cards contradict are now
pinned with a citation: GLM 4.7 Flash caps output at 4K rather than the
reported 128K, and MiniMax M2.5 takes 196K of context rather than 1M. Both
were wrong in the direction that makes harnx ask for more than the model
accepts.

Kimi K3 (`us.moonshotai.kimi-k3`) is added by hand because LiteLLM carries no
Bedrock listing for it yet, and becomes the Bedrock fallback for Oracle, Plato,
Hephaestus, Daedalus, Sisyphus, Melpomene, Momus, Polyhymnia and Zosimus. It is
the only frontier-class open-weight model on Bedrock, and its 1M context and
vision close gaps the other Bedrock choices cannot. It costs about three times
GLM 5 on input and five times on output, which is acceptable only because it
sits last in every chain selecting it; the mid-tier agents keep GLM 5.

AWS documents Kimi K3 rejecting a Converse request that replays earlier
reasoning. That does not reach harnx: the model returns reasoning without a
signature, so the existing signature gate already omits the block, and both
packages reach Bedrock through the OpenAI-compatible endpoint, which never
replays reasoning at all. Both paths were verified with two-turn tool-calling
sessions against a live account.

#### Add cached-token cost accounting. Every provider now normalizes token usage to

the OpenTelemetry-subset convention (`input_tokens` includes cache tokens;
cache-read and cache-write are subsets), and cost is computed with a single
formula that prices uncached input, cache-read, cache-write, and output
separately. Cache prices (`cache_read_price`/`cache_write_price`) are
auto-generated from LiteLLM. Prometheus gains `harnx_llm_tokens_total{type=cache_read|cache_write}`
and cache-inclusive `harnx_llm_cost_dollars`; OTel spans gain
`gen_ai.usage.cache_read.input_tokens`, `gen_ai.usage.cache_write.input_tokens`,
and `harnx.gen_ai.cost.usd`. A per-model `cache_accounting: subset|disjoint`
flag lets an OpenAI-compatible proxy fronting a disjoint backend be priced
correctly.

#### Replace NATS transcript headers and denormalized session indexes with canonical KV session metadata and activity records, including redacted metadata HTTP APIs.

This is a hard protocol cut: pre-upgrade NATS sessions are not migrated and
must be cleared before upgrading all frontends and workers together.

#### Add a `codex` client type that authenticates with a ChatGPT Pro/Plus/Team subscription instead of a metered `OPENAI_API_KEY`.

After you run the official `codex` CLI's `codex login` once, harnx reads the OAuth credentials from `~/.codex/auth.json`, refreshes the access token automatically when it expires, and sends requests to OpenAI's Codex backend using the Responses API. Configure it with a `clients/codex.yaml` file (`type: codex`) and select models like `codex:gpt-5`. The client reuses OpenAI's built-in model catalog, so new models arrive automatically as you update harnx. Tokens are held in memory only — harnx never writes back to `auth.json`, so it won't interfere with the Codex CLI. See `docs/providers.md` for setup. This uses the same first-party client path as the Codex CLI and depends on endpoints OpenAI hasn't published as a stable public API, so treat it as best-effort for personal subscription use.

#### Sub-agent delegations now record a durable start entry in the parent session log

carrying the child session_id, so a parent agent can resume or inspect a sub-agent
session even when the delegation is interrupted before returning. This adds a new
`sub_agent_started` transcript entry; in multi-instance clusters, deploy readers
that understand it before workers that write it.

#### Let a client name the model catalog it inherits, instead of deriving it from

the filename.

Client configs gain `model_catalog:`, naming a provider block in the shared
`models.yaml`:

```yaml
type: openai-compatible
model_catalog: bedrock
api_base: https://bedrock-runtime.us-east-1.amazonaws.com/openai/v1
```

Until now the filename decided, and for `openai-compatible` clients it did so
by prefix. That made the file's name load-bearing in ways that were easy to
trip over: `deepseek-proxy.yaml` inherited the DeepSeek catalog whether or not
that was intended, and a sensibly-named `aws-prod.yaml` inherited nothing at
all, leaving its models with no context limits, prices or capabilities. The
field also works for native client types, so a `claude` client can borrow a
different block without being renamed.

The filename fallback is unchanged and still applies when `model_catalog` is
absent, so existing configurations keep working. Naming a catalog that does
not exist logs a warning and inherits nothing rather than quietly falling back
to the filename, so a typo surfaces instead of substituting models nobody
asked for; explicitly listed `models:` entries still apply.

The shipped package clients, the example configs and the provider and package
docs now name their catalog.

#### Stop the front-end and worker broker split for local sessions by making the deployment model unambiguous. When `HARNX_NATS_SERVER` is unset, front-ends (`harnx`, `harnx-serve`) always self-host a local broker and worker for `__local__` sessions and ignore operator `HARNX_NATS_URL` and `HARNX_NATS_TOKEN` for local session routing. This fixes issue #2021, where front-ends given external NATS credentials connected their session side to the external cluster while the spawned worker ran against an elected pod-local broker, causing sessions to silently hang.

If you set `HARNX_NATS_URL`/`HARNX_NATS_TOKEN` on `harnx-serve` (or the CLI/TUI) to reach an external NATS cluster, that no longer joins the cluster — the front-end self-hosts a local broker. Set `HARNX_NATS_SERVER=<name>` and add `nats_servers/<name>.yaml` (which can use `${HARNX_NATS_URL}`/`${HARNX_NATS_TOKEN}`).

#### feat(nats): introduce core hooks-over-NATS protocol and worker dual dispatch.

Adds the `harnx-hookset` protocol crate and `harnx-hookset-server` daemon for NATS hook registration and request/reply execution. Worker dual dispatch runs NATS hooks alongside existing inline hooks, while hook supervision and config migration are deferred to future slices. References #1224.

#### MCP servers now return recoverable tool failures and argument validation errors as `CallToolResult` with `is_error: true` instead of JSON-RPC protocol error frames (`Err(ErrorData)` / `McpError`), allowing client agents to self-correct without terminating the session (#1862).

Note for client authors (such as kagent or other MCP client consumers): domain failures and argument validation errors are now returned as `CallToolResult` with `is_error: true` rather than JSON-RPC error frames (`Err(ErrorData)` / `McpError`). Client agents receive the error as tool result content and can self-correct instead of encountering a fatal protocol exception. JSON-RPC error frames are reserved for protocol violations, unknown tool names, and broken transport state.

#### feat(nats): convert `bash`, `plans`, and `grep` to native toolset servers with binaries named `harnx-bash-tools`, `harnx-plans-tools`, and `harnx-grep-tools`.

These three tool servers now implement the `Toolset` trait and run directly, dropping the `harnx-mcp-bridge` wrapper process. `--mcp-stdio` mode is retained on all three for backward compatibility. `harnx-mcp-bridge` stays as the adapter for external stdio MCP servers (fetch/exa/context7). The bash sandbox, git-snapshot history, proxy-auth hook, and the plans retention loop are unchanged. References #1224.

#### feat(nats): convert `fs` to a toolset server and rename crate/binary `harnx-mcp-fs` → `harnx-fs-tools`.

The `fs` tool server now implements the `Toolset` trait and runs directly, removing the `harnx-mcp-bridge` wrapper process. `--mcp-stdio` mode is retained for backward compatibility. References #1224.

#### feat(nats): migrate `fs` and `bash` MCP servers to run bridged over NATS via `harnx-mcp-bridge`. Add `--default-root-cwd` to `harnx-mcp-fs` and `harnx-bash-tools` to seed allowed roots from process CWD with `$HOME`-ancestor protection. Export ambient `HARNX_PACKAGE_DIR` to NATS tool servers so bundled hooks resolve when wrapped in `harnx-mcp-hooks-proxy`.

**Behavior change**: Running fs/bash from `$HOME` (or a `$HOME`-ancestor directory) now denies access with a warning — the `$HOME`-ancestor guard blocks the CWD default. To allow operations from `$HOME`, pass `--root $HOME` explicitly. References #1224.

#### Support the NATS WebSocket transport (`ws://`, `wss://`) in `nats_servers/<cluster>.yaml`

and `HARNX_NATS_URL`, so harnx can reach a broker behind an HTTP load balancer such as an
AWS ALB that requires x509 client certificates. `tls_ca` and `tls_cert`/`tls_key` can now
also be used together, and a new `ignore_discovered_servers` setting controls whether the
peers a clustered broker advertises are added to the connection's server pool.

#### A worker launching its own tool servers now starts them per session based on the session's agent, instead of one fixed set at startup. A session whose agent uses different tools than the worker's own config gets the right servers, and a worker with several agents no longer pays for tool servers a given session never calls. A server with no active session using it lingers briefly (to survive back-to-back sessions reusing it) before it actually stops.

One consequence: a tool server that failed to register no longer gets retried by a background loop for the lifetime of the worker process. It now retries the next time some session's agent asks for it — so a server fixed while a long-running session is already active will not come back for that session, only for a new one.

#### Add OTLP/gRPC trace export to `harnx-telemetry` alongside the existing HTTP exporter. Honors `OTEL_EXPORTER_OTLP_PROTOCOL` and `OTEL_EXPORTER_OTLP_TRACES_PROTOCOL` (`grpc` or `http/protobuf`).

**Operator note**: Explicit endpoints like `http://localhost:4318` are preserved as configured. The default port 4317 applies only when no endpoint is configured and `OTEL_EXPORTER_OTLP_PROTOCOL=grpc`. If `OTEL_EXPORTER_OTLP_PROTOCOL=grpc` was previously configured in an environment pointing to an HTTP-only OTLP collector on port 4318, trace export will now attempt gRPC to port 4317. Update endpoint configuration to match the desired collector transport.

#### Support remote `agent@cluster` agents in `harnx-serve` (the HTTP API and Web UI), matching the CLI and TUI.

Agents declared in `nats_servers/<cluster>.yaml` now appear in `GET /v1/agents` (respecting the `role: assistant` picker filter) and can be addressed over HTTP as `/v1/agents/sisyphus%40shared`. Sessions against a remote agent are created, prompted, streamed, cancelled and resumed through the server, with turns running on a worker in the target cluster. A server that only talks to a remote cluster no longer starts a local broker or worker. A declared but unreachable cluster now returns a clear transport error naming the cluster instead of a misleading 404, and remote agents no longer vanish from the listing when their config can't be loaded as a local file. The internal `::__status=` marker no longer leaks into user-facing error messages.

#### Split session inspection into action-entity CLI commands and TUI parity:

- `harnx info session <agent> <id> [--format text|yaml|json]` now displays session metadata only (behavior change).
- `harnx dump session <agent> <id> [--format text|yaml|json] [--follow]` dumps the session transcript (with JSONL for json format, and live streaming via `--follow`).
- Renamed `harnx session delete` to `harnx delete session` and `--list-sessions` to `harnx list sessions`.
- Added `.dump session` and updated `.info session` in the TUI overlay.

#### Standardize logging across every binary. `HARNX_LOG_LEVEL` now configures all of

them (default `info`) and is inherited by subprocesses; `HARNX_LOG_FORMAT=json`
switches every process to one JSON object per line. The `harnx` CLI and TUI log
to `<state dir>/harnx.log` (was `harnx_runtime.log`, a name bug), overridable
with `HARNX_LOG_PATH`. Servers and subprocesses always log to stderr, and a
parent that logs to a file redirects their output there — so the worker and its
tool and hook servers land in the front-end's log instead of a separate
`harnx_worker.log`. `harnx-pkg`, `harnx-proxy-auth`, `harnx-sandbox-run`,
and `harnx-mcp-remote` previously ignored `HARNX_LOG_LEVEL` entirely;
`nats-server` output was discarded.

#### Rename the native time toolset from `harnx-time-server` to `harnx-time-tools` and rename the Git history library from `harnx-mcp-history` to `harnx-git-history`.

Remove the redundant `harnx-mcp-time` server; use `harnx-time-tools --mcp-stdio` for standalone MCP. Remove `harnx-mcp-plans-github` and its internal `harnx-mcp-plans-core` library and `harnx-mcp-plans-hermetic` test binary.

This release includes breaking container packaging changes: the `harnx-mcp-time` GHCR image is no longer published, and `ghcr.io/dobesv/harnx-mcp-plans` is now `ghcr.io/dobesv/harnx-plans-tools`. The plans Dockerfile and CI/release jobs now use the `harnx-plans-tools` name.

#### Fire `SessionStart` hooks from the worker and drop `SessionEnd` support.

`SessionStart` was dispatched by the CLI/TUI frontend, which never has a NATS
hook provider, so the event went nowhere and only logged "NATS hook provider
unavailable". The worker now fires it once per session, on the activation that
creates the session, where the hook servers it launched are reachable. Any
`additionalContext` a `SessionStart` hook returns is injected into the first
turn.

`SessionEnd` is removed. Only the frontend knows a session ended, and worker
activations happen per turn, so there was no place to fire it correctly. Hooks
registered for `SessionEnd` no longer match any event.

#### The NATS worker is now a separate `harnx-worker` binary, and the `harnx worker`

subcommand is gone. Run `harnx-worker --cluster <key>` where you used to run
`harnx worker --cluster <key>`.

Front-ends spawn the worker for the local cluster, so `harnx-worker` must be
installed alongside `harnx` / `harnx-serve` — releases publish it as its own
archive, and it ships in the Docker image. Discovery checks
`HARNX_WORKER_BIN`, then a sibling of the running front-end, then `PATH`.
`HARNX_BIN` no longer plays a part in it.

#### feat(plans): add `content` param for plan body, reject unknown params, and support `parent_issue` for sub-issue nesting

**Plan body via `content` param**
- Plans MCP tools now accept a `content` parameter to set the plan body directly
- Previously only `replace_content`/`append_content`/`replace_in_content` existed for body edits
- A stray `content` param was silently dropped, creating empty plan bodies

**Reject unknown parameters**
- Plan tool params now use `deny_unknown_fields` — unknown params are rejected with an error
- Prevents silent data loss from typos or misnamed parameters

**Sub-issue nesting via `parent_issue`**
- New create-time-only `parent_issue` parameter allows creating plans as GitHub sub-issues of an originating issue
- Enables hierarchical task organization in GitHub Issues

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
- Add durable handoff sequence markers and AG-UI session attach boundaries so clients can reject stale handoff navigation events.
- Keep AG-UI lifecycle events balanced when attaching to active local or remote sessions. Open text, tool, step, and thinking segments now close before run terminals, including after local broadcast lag and remote poll-based completion. Fixes #1043, #1837, and #1830.
- Apply agent variable defaults when restoring sessions so newly added variables with defaults do not cause strict-mode template rendering errors.
- Templated bash tools now render the tool name and supplied arguments in the TUI/CLI transcript instead of just the tool name (#1630).
- Fix macOS bash command timeouts failing with "Operation not permitted" when a process group has already exited. Continue cleanup after failed SIGTERM and tolerate kill errors for exited processes while preserving process identity checks.
- Bridged MCP tools now keep their `_meta.call_template` and `_meta.result_template`, so custom tool call/result templates render again for tools reached through `harnx-mcp-bridge` (#1349). `ToolSpec` gained an optional `meta` field carrying the tool's `_meta`, and the bridge, toolset-server adapter, and NATS tool provider thread it end to end.
- Keep the user's prompt in session history when a model turn is cancelled before its response is accepted. Persist input before model work without accepting late model or tool output.
- Clean up agent hook routes after each completed NATS-backed turn so stale fail-closed hooks cannot block later tool calls.
- Accept successful Codex subscription streams with a missing Content-Type header instead of discarding completions and falling back to an API-key provider. Preserve HTTP status and retry hints for non-JSON streaming errors, and show underlying causes in retry warnings without dumping invalid-stream response bodies.
- Fix web UI showing an alert icon on an in-flight tool call when a session is opened in a second tab. A pending (running, result-less) tool call now renders the pending spinner instead of the amber alert used for approval interrupts.
- Keep managed tool and hook servers alive when Tokio retires the runtime thread that requested their launch.
- Deliver queued TUI follow-ups at the next tool round and make interrupted multi-round sessions resume once without orphan-repair loops or a stuck busy state.
- Route interactive tool approval requests from NATS workers back to the TUI instead of automatically denying them.
- Fix auth-proxy CA bundle paths going stale. The CA temp dir was dropped when `build_runtime` returned, deleting `ca.pem` while the proxy kept running. This left `SSL_CERT_FILE`, `CURL_CA_BUNDLE`, and similar variables pointing at a missing file, which caused tools such as `gh`, `curl`, and Git to report TLS errors. The CA temp dir now lives for the full proxy lifetime.
- Stop the TUI busy spinner after a completed turn when its durable completion boundary arrives just after the live response.
- Expose package-relative sub-agent session tools to agents and wait for their initial NATS registrations before starting the first turn.
- Emit one final model/turn boundary after the complete agent loop and keep attached TUI and web clients in sync with shared session activity.
- Fix Web UI parity for queued messages (#1741) and tool-approval confirmations (#1742). Queued messages in the web UI can now be viewed, edited (restored to composer), or cancelled. Tool approval and session handoff confirmations now display in the web UI, accept approve/deny decisions, and reappear for clients that reconnect while an approval is pending. Mid-turn injection timing for queued messages and NATS tool-approval fanout redesign remain deferred.
- Stop the NATS worker from re-feeding a turn's own user messages back into itself. The header-insert migration re-maps a headerless session's leading user block onto the migration's log seq, which sits above the turn's seed cursor, so the mid-round injection callback read the prompt the turn was already answering as a new message. Injected text was also persisted as a fresh user log entry, so every injection guaranteed another one on the next tool round and left a leftover message the end-of-turn drain ran as another turn — the TUI kept spinning and queued replies never started a loop. Worker turns no longer send their prompt to the model twice either.
- Keep `harnx dump session --follow` tailing when a transient JetStream history refresh fails.
- Fix the agent-handoff tool confirmation modal so the allow/deny options stay visible, the input preview is markdown-rendered and no longer clipped, and the prompt renders as a full-width panel.
- Prevent test environment races from overwriting user configuration, preserve embedded model metadata alongside custom client models, and validate shipped agent model references. Model-list APIs now evaluate the current client configuration on every call and return owned values. Add the missing Gemini client used by the coding package's compaction agent.
- Return successful tool-approval decisions when a worker's acknowledgement is lost but the decision is already durable. Repeating the same approval or denial is idempotent and does not execute the tool twice.
- Interrupt requests and prompt appends read only the session log's last entry before their fenced append instead of the whole transcript, so their latency no longer grows with the session's length. The worker's interrupt hint check and its tail lookup for fenced appends read the same single entry.
- Show pending tool responses when a remote session still has an active worker lease.
- Fence live session events against interruption so buffered output from a turn that was already stopped cannot change the TUI's current turn, while committed transcript history stays visible.
- Stop leaking `llama-server` subprocesses on Linux. The process registry kept each server alive in a `static`, which Rust never drops at process exit, so `kill_on_drop` never fired and every exit stranded a running server. Servers are now tied to their parent by the kernel and exit with it. macOS and Windows have no equivalent parent-death signal and still strand a server on exit.
- Initialize canonical session metadata when opening the local TUI session picker so a fresh broker shows an empty picker instead of an availability error.
- The MCP bridge no longer passes the worker's NATS identity (`HARNX_INSTANCE_ID`, `HARNX_NATS_URL`, `HARNX_NATS_TOKEN`) to the server it wraps. The bridge is the process that registers over NATS; everything below it speaks MCP on stdio. Leaking those let a descendant conclude it had been launched by a worker and switch protocols — a sandbox shim running `harnx-proxy-auth` as a stdio hook did exactly that, then served NATS instead of answering the stdio handshake, so the wrapped server was never launched and the bridge timed out after 30s. Servers wrapped in a sandbox shim now start under a worker as they already did from a shell.
- Keep tool calls shown as running when the Web UI monitors a session whose worker lease is active, and ignore redundant persisted results for calls that already completed.
- Support file and pasted-text attachments in NATS-backed TUI and web sessions.
- Route `harnx-serve` session discovery and restoration through the canonical NATS session store instead of legacy session YAML files.
- Create session transcript and cluster activation streams with the configured NATS replica count.
- Keep nested and concurrent agent tool calls attached to their own session execution.
- Keep local sessions exclusively in NATS and restore their transcripts in the TUI across restarts and session switches.
- Plans, bash, and grep tool servers now return filesystem and validation errors as recoverable tool results instead of fatal errors, so a failed tool call no longer halts the agent session.
- Preserve chronological message order when a compacted session keeps one live message.
- Fix provider switching and fallback replaying incompatible reasoning signatures, which caused HTTP 400 responses and wedged affected sessions. Tool calls now retain reasoning provenance, request builders apply destination-specific import handling, and imported anonymous calls receive request-local correlation IDs. Fixes #1804.
- Keep TUI tool-confirmation routing alive for queued continuation turns and deny promptly when the frontend detaches.
- Recover frontend-owned local workers when the shared local NATS broker's owning frontend exits.
- Recover local sessions when a worker process remains alive but stops responding, confirm cancellation durably across worker replacement, and stop orphaned sub-agent rows from spinning indefinitely.
- Keep workers available for pending session reactivation after transient NATS activation-stream heartbeat failures.
- Refresh NATS tool discovery after activating on-demand tool servers so the first model request includes their declarations.
- Remove stale direct-MCP command completions and document package tool-server patching.
- Stop logging a spurious "declining to lower" replica-count notice when a NATS KV bucket already has exactly the requested number of replicas. Only a request that would genuinely lower the count is logged now; an equal request is a silent no-op.
- Prevent local workers from being stopped by inherited terminal theme queries, and include the worker PID in slow-start notices for easier diagnostics.
- NATS tool discovery now reaches the LLM schema, package-aware `<server>_<tool>` naming is restored through one worker `ServerIdentity` module, and package/config identities prevent the #1350 server collision.
- Restore automatic terminal and browser title updates during a session. Title and compaction completion events emitted from detached maintenance tasks now reach the owning session's event sink instead of being lost to the worker's process-global sink.
- Show token usage once per completed turn instead of after every model call. The turn-end usage line now sums the whole tool loop, renders on its own line in the CLI (no longer appended to streamed text), and uses the same 📥/📤/💾 format as the status bar. Removes the inconsistent inline per-call usage lines in both the TUI and CLI.
- Keep session actors responsive to commands during periodic cancellation status refreshes from NATS, and prevent delayed poll results from overwriting newer command state.
- Abort a session actor's in-flight turn task when the actor stops, including on panic. Dropping the actor requests cancellation through `JoinHandle::abort()`, so a pending write may be dropped and a replacement actor may overlap until the old task terminates. This bounds the double-writer window instead of eliminating it; a strict single-writer guarantee would require a registry-side join or actor-mediated writes.
- Announce web approval notices and errors to screen readers and prevent approval buttons from submitting enclosing forms. Consolidate session usage context and document durable approval and cancellation behavior.
- Scope sessions by the exact agent name and local session ID, allowing different agents to reuse IDs such as `review-12345` independently. Use SHA-256 storage and stream names to preserve case sensitivity on all filesystems. Require an explicit agent for session commands. Start fresh sessions after upgrading; earlier stream names are not migrated. Remove unavailable or incorrectly named tool suggestions from sub-agent errors and runtime notes while retaining the child session ID.
- Keep successful persistent-hook startup output out of warning logs, make proxy-auth stdout strictly JSONL when launched as a persistent hook, and stop printing AWS credential bearer tokens.
- The `sub_agent_progress` custom event now carries an optional `title` field when the sub-agent session has a title, enabling UIs to display meaningful names for delegated tasks.
- Recover completed sub-agent status and counters in attached TUI sessions while the parent continues working, including across compaction. Preserve queued live events and handoffs during recovery, and preserve live counters when start events are repeated.
- Recover the shared local NATS broker in the background while preserving its endpoint and surviving workers. Share bounded read/CAS recovery, lease-safe retries and acknowledged tool/hook replies across the runtime. Report a sub-agent whose completion cannot be established instead of waiting on it indefinitely, and restore missed sub-agent completion from durable results. Restart all local frontends and update worker/tool/hook binaries together to enable the recovery contract.
- Reword the sub-agent `session_prompt` tool and `session_id` parameter descriptions so agents stop inventing custom session IDs. The old copy suggested "an unused ID such as review-12345 to create that exact session", which led models to make up an ID for every delegation and risked reusing sessions unexpectedly. The descriptions now lead with omitting `session_id` to get a generated ID (the default for a new delegation), explain that continuing a session requires the exact ID returned by a prior `session_prompt`/`session_new` call, and warn not to invent an ID.
- Sub-agent delegation and handoff now use short session IDs instead of full UUIDs.
- TUI: show a packaged sub-agent's canonical name (e.g. `@ pantheon/momus`) in the delegation tool-call line instead of the sanitized tool-name form (`@ pantheon__momus`).
- Restore the custom markdown rendering of tool calls for the bash, fs, plans, time, and sub-agent tool servers. Their native toolsets never advertised the display templates, so the TUI fell back to a generic YAML dump of the arguments.
- TUI transcript detail view now shows the full, untruncated tool result the agent sees. Previously pressing ENTER on a tool call only re-showed the collapsed user-facing summary; it now includes all content parts (including assistant-audience text) that were hidden or truncated in the inline row.
- Fix TUI Ctrl+C reporting "timed out appending the interrupt" on long sessions. The interrupt request now runs as its own task instead of being advanced one broker round trip per render tick, so it is no longer paced by the render loop. Broker read time still grows with the session's length.
- Fix the TUI incorrectly switching to idle state while a prompt task is still active. Sub-agent events are now represented using a structural `AgentEvent::SubAgent` variant, replacing out-of-band source tracking. When a nested sub-agent completes or fails, its output is rendered under its own source heading without clearing the main task's busy spinner.
- Let long-running sub-agent calls wait for lease-backed completion without implicit idle or one-hour deadlines, while detecting unavailable NATS tool servers through their registrations.
- Web UI: send subsequent messages via JSON-RPC session/prompt and follow the AG-UI stream instead of a streaming run per message; remove the client-local queue.
- Show running, completed, and failed sub-agent sessions in the Web transcript and open their child transcripts with browser-history navigation.
- Replace the web UI placeholder favicon with the Harnx icon and adapt its colors to the browser's light or dark theme.
- Show server-side run failures, including missing local worker binaries, in the Web UI and log their full cause in harnx-serve.
- Surface worker session failures in the UI instead of hanging, and load file-backed agent variables in the NATS worker.
- The NATS worker fails with the variable's name and description when an agent declares a variable nobody supplied, instead of an opaque template error.
- TUI: show the sub-agent's final reply in the parent session transcript.
- Fix web UI transcript width and assistant message divider styles. Relaxed the max-width to use screen space better on large displays, and replaced boxed assistant borders with clean spacing and dividers.

#### Fix ACP `session_prompt` failing with a bare "Invalid params" when a sub-agent model passes an empty or made-up `session_id`.

Empty or whitespace-only `session_id` values are now treated as omitted and start a new session instead of being forwarded verbatim. Unknown session IDs (in both `prompt` and `cancel`) now return an actionable error telling the model to use a real ID or omit it to start a new session. The `session_prompt` tool and `session_id` parameter descriptions now spell out how to continue a conversation versus start a new one, and warn against inventing session IDs.

#### Sandbox allowlist entries now keep the symlinks they were written with. A relative entry is still made absolute against the working directory, but nothing beyond that is resolved; symlinks are followed only when checking a path against a grant.

Grants were previously canonicalised at insertion, which had two consequences. It widened a grant to wherever a symlink pointed, so allowing a link could hand over its target. And it lost the path callers actually use: on merged-`/usr` systems `/lib64` collapsed into the `/usr/lib64` entry already present, so the sandbox never mounted `/lib64` and every dynamically linked binary failed to start, because loaders are named absolutely as `/lib64/ld-linux-x86-64.so.2`. That surfaced as `bash_exec` failing every command with `sandboxing failure: No such file or directory`.

A leading `~` in an allowlist entry now resolves against the home directory too. Config files and tool-server arguments are read without a shell, so `--allow-read ~/.config/foo` arrived literally and was treated as relative to the working directory. `~user` is left alone, since resolving another account's home would need a passwd lookup.

#### Fix the web build against `@assistant-ui/react` 0.15, which removed the `useThread`, `useMessage`, `useComposerRuntime` and `useThreadRuntime` hooks.

State reads move to `useAuiState`, which takes a selector over one combined state object, so `useThread(s => s.isRunning)` becomes `useAuiState(s => s.thread.isRunning)` and `useMessage(s => s.role)` becomes `useAuiState(s => s.message.role)`. The two runtime handles come off `useAui()` instead, as `aui.composer` and `aui.thread`, and keep the same methods.

#### Bootstrap pnpm's native executable through Corepack before using a sandboxed pnpm

shim during `cargo xtask install`, preventing read-only cache errors after pnpm
version updates.

#### Package managers launched through Corepack now run inside the sandbox without extra flags. `~/.cache/node/corepack` is granted exec by default.

Corepack spawns the pinned package manager straight out of that cache. Through pnpm 11 it spawned a script and ran it via `node`, which the existing exec grant on `node` covered. pnpm 12 ships a native binary instead, and `~/.cache` is a read+write default with no exec, so the download succeeded and the spawn failed with `Could not run the pnpm binary at ~/.cache/node/corepack/v1/pnpm/<version>/pnpm-native: EACCES`. Until now the only way past it was to patch your own shim.

The cache is listed under exec rather than read/write/exec on purpose. A more specific grant replaces the one it sits inside, so the exec entry also revokes the write this subtree used to inherit from `~/.cache`: sandboxed code can run the cached package manager but can no longer replace it with something the host will execute later. That makes this a tightening of the default posture, not a relaxation.

Two consequences worth knowing. Corepack can no longer download a *new* package manager version from inside the sandbox, so run `corepack install` on the host after changing a `packageManager` field. And defaults are skipped when the path does not exist, so on a machine that has never run Corepack the first sandboxed invocation still fails and the next one succeeds. Grant `--allow-rwx ~/.cache/node/corepack` if you would rather let the sandbox fetch releases itself.

#### Drop the `fs4` dependency and lock files through `std::fs::File` instead.

`File::try_lock` and `File::unlock` were stabilised in Rust 1.89, and the inherent methods shadow `fs4`'s extension trait, so the crate was already being bypassed at every call site. Contention and I/O errors now arrive as one `TryLockError`, and a small helper keeps them apart: another process holding the lock makes this one a follower, while an I/O error has to surface rather than be read as a lost election.

#### Make committed-handoff navigation, token usage, sub-agent progress, and

tool-approval state durable in the session log so every client recovers them by
replay. Previously these were advisory-only fan-out events, so a client that
wasn't attached when they fired (reconnect, a second client, a backend restart,
or a different harnx-serve process) never saw them.

- Handoff, usage, and sub-agent start are recorded as durable session-log
  entries and rehydrated on attach; clients dedupe live vs. hydrated events by
  marker id.
- Tool approvals are now a worker-owned durable protocol. The lease-holding
  worker is the single writer of the approval request and decision; any
  harnx-serve routes a decision to it, and lease+fence gives single-winner
  semantics (no double-apply under concurrent or duplicate submissions). Pending
  approvals survive reconnect and backend restart, and the web and TUI clients
  use the same worker-routed path. The web approval UI now reviews one tool call
  at a time.
- Loading pre-change sessions still works (additive schema).

#### Keep web and TUI clients synchronized on canonical session IDs, live session activity, and complete reloaded assistant replies. Prevent hydration from duplicating externally submitted prompts, keep title maintenance inside its session lease, distinguish message roles, report unavailable session discovery, and recover damaged tool transcripts with visible warnings.

Keep the web installer lockfile and Assistant UI dependency family aligned so frozen installs and production builds succeed.

#### Fix request patches for the Opus 4.7/4.8 effort aliases and the `gpt-5.6-*:high` aliases, which silently did nothing. jaq (unlike jq) won't create a missing parent object for a nested path assignment, so `.body.output_config.effort = "high"` failed at runtime and took the rest of the patch with it — those models were sent `temperature`/`top_p` and no thinking or effort config.

A failing request patch is now reported as an error naming the patch source, the expression, and the jaq message, instead of only a `warn!` that needed debug logging to see.

#### Say why the local worker died when it never becomes ready.

`LocalWorkerSupervisor` gave up after three worker exits with `local worker
exited 3 times without becoming ready:` and nothing after the colon. The exit
status was available and only logged, and the message tailed a log file that a
process without a configured logger never opens — so every test binary, and
every embedder that logs nothing, reported a startup failure with no evidence in
it.

The message now names each exit status and quotes what the worker printed. When
the parent has no log file to share, the supervisor captures the worker's output
into a temporary file of its own rather than discarding it.

#### Fix a panic on every TLS connection to a NATS broker that did not set `tls_ca`, including

plain `tls: true` and the client-certificate mTLS configuration. Harnx now builds the rustls
config itself, naming the crypto provider, instead of leaving async-nats to resolve a
process default that this workspace makes ambiguous.

#### Make `cargo xtask install` disable Corepack's pnpm download prompt so web asset

installation can run unattended, and synchronize the pnpm lockfile with the
current workspace overrides and package manifest. Keep web builds concise by
hiding Vite's per-asset size report while preserving build warnings.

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

#### Make `cargo xtask install` prepare the pnpm version pinned by the web project

with Corepack, and run every pnpm command from `web/` so Corepack always finds
that version before building the web UI.

#### Fix promptless AG-UI run showing idle when remote worker is active

When a Web UI client opens a promptless `/run` against a session whose local `SessionActor` is `Idle` but a remote NATS worker holds the lease, the AG-UI endpoint now follows the remote worker's advisory stream instead of terminating immediately with a synthetic `RUN_FINISHED`. This prevents the Web UI from showing an idle (Send button, no spinner) state while a remote worker is actively processing a turn.

The remote-follow path:
- Emits `RUN_STARTED` (exactly one)
- Hydrates history snapshot (MessagesSnapshot)
- Attaches to the session's NATS advisory stream and translates events to AG-UI frames
- Terminates with `RUN_FINISHED` when a matching durable `TurnEnd` is observed; sustained lease absence is handled separately as crash detection
- Handles worker crash (lease absent for sustained interval with no `TurnEnd`) by forcing finish
- Handles race condition (turn ended between lease sample and stream attach) by checking for existing `TurnEnd` and finishing immediately

#### The OpenAI Responses parser now surfaces an error when a streamed tool call has non-empty but malformed JSON arguments, instead of silently replacing them with an empty object `{}`.

Both the non-streaming (`openai_extract_responses`) and streaming (`responses_finalize_tool_call`) paths previously did `serde_json::from_str(..).unwrap_or_else(|_| json!({}))`, so a truncated or invalid arguments buffer produced a tool call with no arguments rather than reporting the failure. They now propagate the parse error with the tool name and raw arguments, matching the chat parser. An empty arguments string still defaults to `{}`.

#### Update `rmcp` to 3.x.

The MCP server trait now returns `CallToolResponse`, an enum whose other variants cover elicitation and long-running tasks. Every server here answers in one step, so tool dispatch moved to its own method returning a plain `CallToolResult` and `call_tool` converts. `ListToolsResult` gained the SEP-2549 caching fields and is built with `ListToolsResult::with_all_items`, which fills them in and marks the result complete. `Meta` is now `MetaObject`, and `StreamableHttpServerConfig::with_stateful_mode` is `with_legacy_session_mode`.

#### Print the Web UI URL on `harnx-serve` startup and label the API endpoints as POST-only.

Startup previously advertised only the `/v1/embeddings` and `/v1/rerank` endpoints, which are POST-only and can't be opened in a browser, and never showed the Web UI URL served from `/`. The startup banner now leads with the Web UI URL and derives the advertised host/port from the socket's real bound address, so wildcard binds (`0.0.0.0`, `::`) map to loopback and ephemeral ports (`:0`) resolve to the actual port.

#### Spawned server processes — tool servers, hook servers and the MCP bridge — now install a logger, so the diagnostics they already emit reach the worker log instead of being discarded. The MCP bridge forwards its wrapped child's stderr line by line, which previously went nowhere: a `context7` or `exa` server failing on a missing API key produced no output anywhere. The bridge also logs the command it is starting and the tool count once ready, so a server still initialising is identifiable rather than silent. Set `HARNX_LOG_LEVEL=debug` to see the wrapped child's own output.

A tool server that has not registered but whose process is still running is now reported as possibly still starting, naming the log to look in, rather than as having failed to start.

#### Fix spurious 503s from `harnx-serve` when a request lands on a session whose actor is reaping itself.

An idle session actor stops after 5 seconds and removes itself from the registry. It used to do that without regard for callers, so a request that had already picked up its handle sent commands into a closed channel and got `session actor unavailable` or `session actor dropped ... reply` back as a JSON-RPC 503 — for a session that was perfectly resumable. The reap now happens atomically with the liveness check: an actor only removes itself while the registry holds the last handle to it, so no in-flight request can be talking to it, and otherwise it waits another interval. Handing out a handle also treats an entry whose channel is closed as no actor at all and spawns a replacement, so a session survives an actor task dying on its own (a panic) instead of failing every later request for that key.

#### Stop the non-interactive CLI from printing raw `[event] LogSeqAssigned { seq: N }` debug lines on stderr during `prompt` runs.

`SessionEvent::LogSeqAssigned` is persistence bookkeeping: the TUI patches transcript rows with the assigned log sequence so edit/delete/rewind can target the right entry, but the CLI makes no use of it. It had no explicit match arm in the CLI event sink, so it fell through to the `[event] {other:?}` debug catch-all and printed once per log write. It's now dropped silently, matching how the sink already ignores other internal-only events.

#### Fix automatic session-title generation when running a package agent (e.g. `pantheon/sisyphus`).

A globally-configured `title_agent` was resolved relative to the active agent's package, so a top-level `title-agent` was looked up as `<package>/title-agent` and never found — title generation was silently disabled. Global title agents now resolve at the top level, while an agent's own `title_agent` frontmatter still resolves package-relative.

Also surface title-generation failures instead of failing silently: a new `TitleGenerationFailed` event is shown in the TUI, CLI, server (AG-UI), and web client, carrying the full error chain. Background title-agent output is isolated from the main transcript. Adds a `.title` command to view the current title and guard state and `.title generate` to (re)generate on demand, shows the title in `.info session`, and adds logging to the title-generation path.

#### Keep TUI tool approvals pending until the user responds instead of automatically denying them after 30 minutes. Cancellation and frontend shutdown still end the approval wait.

Preserve synchronous confirmation support on both current-thread and multithreaded Tokio runtimes.

#### Recover pending tool invocations automatically after a worker restart. Tool servers can return saved replies, retry idempotent operations, or reattach sub-agent turns without duplicating their prompts. Fix a lease-release race that could delay restart recovery and false cancellation failures when completed execution records are pruned concurrently. This upgrades the internal tool protocol; restart all frontend, worker, and tool-server instances together.

Preserve completed child results and tool-call order during replay, and verify the original logical tool-server identity and current worker ownership before redispatch.

Reduce worker stack usage during session activation to prevent stack overflows exposed by nested sub-agent execution on Windows debug builds.

#### Stop logging spurious `template error in tool '...' result_template: undefined value` warnings (#1537).

Tool call/result display templates rendered under MiniJinja's Lenient undefined mode, which still raises on attribute/index access into an undefined intermediate. The shared plans result template `{{ result.content[0].text | default('') }}` walks into `result.content`, which is absent on recoverable-error results (`{"is_error": true, "error": ...}`), so it raised before `default('')` could apply and every plans/time tool logged a warning on its error path. Templates now render with Chainable undefined behavior so `default()` is honored; syntax errors and other hard failures still surface.

#### fix(commands): decouple `Command.name` from usage hints to fix tab-completion

Commands whose registered name embedded usage syntax (e.g. `.rewind <n>`,
`.edit message <n>`, `.info env [name]`) tab-completed to the literal usage
string instead of a real command/subcommand.

- Add a dedicated `Command.usage: Option<&'static str>` field plus a
  `Command::with_usage()` constructor so `name` stays a clean dispatch/
  completion key while `.help` still renders the argument syntax.
- Split placeholder usage out of the affected command names.
- Deduplicate first-word completions by bare name in the TUI.
- Add real subcommand completions for `.edit` and `.delete`.
- Add regression tests asserting completions never surface `<n>`, `[server]`,
  `[name]`, or `<n>-<m>` literals.

## 0.33.4 (2026-07-23)

### Features

- Add OpenAI `/v1/responses` support so gpt-5.6 reasoning models work with function tools and `reasoning_effort` (blocked on `/v1/chat/completions`). New reasoning-level model aliases `gpt-5.6-sol:high|max` and `gpt-5.6-terra:high|max` route to `/v1/responses` via a new `endpoint` model field, with cross-turn reasoning replay (`reasoning.encrypted_content` via `thought_signature`), `store: false` default overridable through a new `patches.responses` client-config key.

#### feat(mcp-remote): add stdio→HTTP MCP proxy binary

Add `harnx-mcp-remote` — a stdio-based MCP proxy for remote HTTP MCP servers. Supports forwarding negotiated MCP capabilities such as tools, prompts, and resources over both streamable HTTP (MCP 2025-03) and legacy SSE (MCP 2024-11) transports via rmcp's unified StreamableHttpClientTransport. Auth via bearer token, custom headers, and mTLS, configurable through CLI flags and most settings via env vars.

### Fixes

- include failing expression and input kind in runtime error logs (#1088)
- forward model errors via harnx:error meta instead of plain text (#964) (#1128)
- Fix Gemini requests failing with a 400 "Role 'function' is not supported" error. Tool-result turns are now sent with the `user` role, which is the only valid container for `functionResponse` parts (Gemini accepts only `user`/`model` roles). Newer Gemini endpoints reject the previously-tolerated `function` role.

#### fix(models): require max_tokens for modern Claude Sonnet/Haiku models

`claude-sonnet-5` (and other 4-5-generation-or-newer Sonnet/Haiku base models)
were emitted without `require_max_tokens: true`, so requests omitted
`max_tokens` and the Anthropic Messages API rejected them with
`max_tokens: Field required (400)`.

`scripts/update_models.py` now derives `require_max_tokens` by model name via a
new `claude_requires_max_tokens()` helper (Sonnet/Haiku >= 4-5 and any bare
major >= 5), so current and future releases get the flag automatically. Opus
models remain governed by the existing adaptive-thinking logic. Regenerated
`crates/harnx/models.yaml` accordingly.

#### chore(models): add gemini-3.6-flash and gemini-3.5-flash-lite to the catalog

Add the two Gemini models that reached GA on 2026-07-21 as curated entries in
`crates/harnx/models.yaml`, ahead of their appearance in the upstream LiteLLM
registry. Pricing is carried forward from the prior flash / flash-lite tier and
will be overwritten by LiteLLM data on the next `scripts/update_models.py` sync
(the sync preserves curated models not yet in the registry).

## 0.33.3 (2026-07-21)

### Features

- bring web UI to TUI parity with GFM markdown and collapsible tool cards (#1031)
- fix and harden hook-based auth injection (Jira/GitHub) + startup handshake (#1050)
- render system prompt at request time with tool and model awareness (#1055)
- add automatic LLM-driven session title generation (#1069)
- add cross-process file locking for local sessions (#1077)
- implement agent handoff for Web UI and NATS worker (#1109)
- serialize concurrent file mutations to prevent corruption (#1122)
- Add AG-UI tool summary custom events and context token usage metadata for live and restored sessions.
- Serialize concurrent mutations in the filesystem MCP server to prevent corruption from parallel edits. Same-file edits (write, edit, insert, re_replace) are now serialized via per-file locks, while `rollback_file` takes an exclusive repository-wide lock so it cannot interleave with concurrent edits to other files in the same repository.
- Render agent system prompts at request time with current tool and model context instead of storing them in session transcripts.
- `cargo xtask install` now builds the web UI (`pnpm install` + `pnpm build` in `web/`) and copies the compiled assets into the default directory `harnx-serve` loads from (`<data_dir>/web-assets`, e.g. `~/.local/share/harnx/web-assets`), so a local install serves the web client out of the box. Pass `--skip-web` to install only the Rust binaries. Closes #1040.

#### feat(proxy-auth): send resolved `vars` to executable hooks on each request

Executable (`--hook <path>` / inline shebang) hooks now receive a `vars` object
on every JSONL request containing the resolved, non-secret context that jq hooks
reference as jaq variables — the `fake_*` sentinels and `temp_file_root`. Real
secrets are deliberately excluded (a hook already inherits proxy-auth's process
environment, so putting them in the payload would only widen the logging
surface).

This lets a hook write files into proxy-auth's own per-instance temp dir
(`--fs`'s `$temp_file_root`) — unique per proxy and auto-deleted on exit — and
agree with a sibling `--env` on the path, instead of guessing a shared location.
`example_config/jira-auth-hook.py` uses `vars.temp_file_root` to place its
synthetic acli config exactly where `--env` points `ACLI_CONFIG_DIR`, fixing
`acli` auth in the sandbox (the previous `\($temp_file_root)/harnx-fs-acli`
rendered as `/harnx-fs-acli` because `$temp_file_root` is empty without `--fs`).
The hook also gained verbose per-request tracing (method + host + path +
injection decision) when `HARNX_JIRA_LOG_FILE` is set.

#### feat(hooks): structured notice channel + failure surfacing to the UI

Hooks can now surface messages to the active UI (TUI/CLI/serve) two ways:

- **Structured channel (live hooks):** a persistent hook prints a standalone
  JSONL line `{"notice": {"level": "error"|"warning"|"info", "message": "…"}}`
  on stdout (no request `id`). harnx recognizes it and posts an
  `AgentEvent::Notice`. `harnx-proxy-auth` forwards such lines from its exec
  sub-hooks, so a nested hook (e.g. `jira-auth-hook.py`) can report an internal
  error even while it keeps running.
- **Dead-child fallback:** when a persistent hook process fails to launch or
  exits unexpectedly, harnx emits an Error notice with the child's captured
  stderr tail (deduped per command within 30s).

`jira-auth-hook.py` uses the structured channel to report auth-init failures
(e.g. keyring/config problems) instead of failing silently.

#### feat(hooks): inject `$HARNX_PACKAGE_DIR` into hook processes

Every hook command now runs with a `HARNX_PACKAGE_DIR` environment variable set
to the directory of the package that owns the hook (for hooks defined by a
packaged MCP server), falling back to the config directory for hooks defined
outside a package. This lets packages bundle helper scripts alongside their
config and reference them without hardcoding an absolute path, e.g.
`harnx-proxy-auth --hook $HARNX_PACKAGE_DIR/hooks/jira-auth-hook.py`.

#### feat(commands): add `.info env` to inspect the harnx process environment

`.info env` lists the environment variable **names** harnx (and therefore its
hooks and MCP servers) inherit — values hidden. `.info env <NAME>` prints a
single variable's value. Useful for diagnosing hook/proxy problems (e.g. is
`DBUS_SESSION_BUS_ADDRESS` present, is a token var set) without dumping secrets.

Also adds `example_config/probe-auth-hook.py`: a standalone script that drives a
`harnx-proxy-auth` exec hook (e.g. `jira-auth-hook.py`) directly, showing its
debug/init state and the masked Authorization header it would inject per host.

#### feat(session): cross-process file locking for local filesystem sessions

Processes sharing a local session file are now serialized via a per-session `.yaml.lock` file (`std::fs::File::lock`).
A second process shows "Waiting for session lock…" in the transcript, then acquires
the lock when the first goes idle, reloads the session from disk to pick up entries
written by the prior holder, and proceeds. Session file writes (`save`, `append_event`,
`ensure_log_file`) no longer truncate or drop entries under concurrent access, and
sequence numbers are re-derived from the file while the lock is held to avoid stale
caches.

#### feat(commands): add `.info mcp [server]` diagnostics

Print an MCP server's resolved command, args, env, roots, connection status,
child PID, and — crucially — the exact `command` string of each configured
hook plus the **live PID of any running persistent hook** (e.g. the
`harnx-proxy-auth` process). Seeing the hook command verbatim and its PID makes
it easy to spot YAML-folding/argument-dropping problems or a hook that never
spawned. With no server name, lists all running servers with status and PID.

#### Add a startup message to the harnx-proxy-auth exec-hook protocol. After a hook

prints `READY`, the proxy sends `{"event": "startup", "vars": {...}}` and the
hook may respond with an `env` map that is injected into the sandboxed command
(and write files to `temp_file_root`) before the first request runs. The bundled
`jira-auth-hook.py` now initializes eagerly at startup.

#### feat(session): automatic session title generation

Sessions now get a short, LLM-generated title after the first exchange and
periodically as they grow (every `title_update_threshold` tokens, default
50,000). Configure the generator via `title_agent` (global in `config.yaml` or
per-agent in front matter); leave it unset to disable. Titles are stored as
append-only `Title` log entries, surfaced in local and remote (NATS) session
listings and the serve API, and can be set manually with `.set title <text>`
(which freezes automatic regeneration). Do not use a reasoning model as the
title agent.

#### feat(ui): show the generated session title in the terminal and browser tab

The automatically generated session title now sets the terminal window title in
the TUI and the browser tab title in the web UI (as `harnx — <title>`), updating
live as the title is (re)generated or set with `.set title`. Adds an
`example-title-agent` and `title_agent` / `title_update_threshold` settings to
the example configuration.

### Fixes

- only prefetch selector-matching MCP servers at agent init (#1029) (#1030)
- overhaul transcript history navigation seq mapping (#1032)
- emit streamed notifications in order, not per-chunk tasks (#1038)
- sandboxed acli auth — write synthetic token as YAML !!binary (#1052)
- update dependency @assistant-ui/react to v0.14.27 (#1105)
- update dependency @assistant-ui/react-ag-ui to v0.0.45 (#1106)
- update dependency @assistant-ui/react-markdown to v0.14.6 (#1107)
- Polish web chat UI with breadcrumb navigation, flatter composer styling, auto-growing input, cleaner token status display, and a real queue for submit-during-run behavior.
- Harden the AG-UI web client and harnx-serve content-negotiation server, and polish the web UI. Fixes: the SSE `Accept`-header negotiation now uses strict media-type parsing (honors `q=0`, no longer over-routes values like `text/event-streamish`); empty/whitespace prompts are handled consistently between the SSE and RPC planes; the web client preserves attachments when message content is a string, `null`, or `undefined` (previously dropped) and no longer truncates multi-part attachments. The web UI gains a refreshed look in both light and dark themes (design tokens, message bubbles, structured tool-call blocks, a polished composer, and picker cards). Adds a web unit-test suite (vitest) and expands harnx-serve test coverage.

#### fix(example): jira-auth-hook.py injected auth on the wrong Atlassian host

acli `jira` data calls authenticate to `api.atlassian.com/cli/<cloud_id>/…`
with the api_token; it separately POSTs to `as.atlassian.com/api/v1/batch`
**unauthenticated** (`Basic BLANK`). The hook was matching `*.atlassian.com`,
so it forced the real token onto the `as.atlassian.com` batch call — which
Atlassian rejects there — aborting acli before it reached the working
`api.atlassian.com` data call ("unauthorized").

Now the hook injects only for the hosts acli authenticates to: `api.atlassian.com`
and the configured site. `as.atlassian.com` is left untouched. (Verified against
a capture of a working interactive `acli jira project list`.)

#### fix(example): sandboxed acli authenticates again — synthetic token written as YAML `!!binary`

`jira-auth-hook.py` wrote the synthetic acli config token as a plain string.
acli stores its token as an encrypted SecretStore blob it expects as a YAML
`!!binary` scalar (the YAML parser base64-decodes it before acli decrypts).
With a plain string, acli failed to decrypt and aborted with "failed to
retrieve authenticated status" **before** ever calling `api.atlassian.com`, so
the proxy's on-the-wire token swap never ran and the sandboxed `acli` reported
unauthorized. This restores the `!!binary` format (originally fixed in the
inline `bash.yaml` config, dropped when the logic moved into the hook) across
all three `jira-auth-hook.py` copies.

The hook now also sources the token per platform automatically — `secret-tool`
on Linux and `security find-generic-password` (login keychain) on macOS —
instead of assuming `secret-tool`; `HARNX_JIRA_TOKEN_CMD` still overrides it.
The Jira docs recipes now use `jira-auth-hook.py` directly rather than an inline
config that re-serialized the token as a plain string.

#### fix(packages): bash.yaml proxy-auth hook silently dropped all args after the first

The `harnx-proxy-auth` hook command in `packages/{pantheon,coding}/mcp_servers/bash.yaml`
is a folded (`>-`) YAML scalar. Its jq `then`/`end` lines were indented deeper
than the `--hook` they belonged to, so YAML preserved those as **literal
newlines between arguments**. Because the hook runs via `sh -c`, each newline
was a command separator — `sh` executed `harnx-proxy-auth --hook '<first hook>'`
and discarded everything after it (`--hook` for api.github.com, `--env`, and
`--hook …/jira-auth-hook.py`), reporting `sh: --hook: not found`.

Result: GitHub API (`api.github.com` Bearer) auth was never injected, the acli
config dir was never set, and the Jira auth hook never ran (hence no log file).
Fixed by aligning the jq continuation lines with `--hook` so the scalar folds
to a single space-separated command; verified all arguments now reach
`harnx-proxy-auth`.

#### fix(example): robust config parsing, lazy init, and diagnostics for jira-auth-hook.py

- **Config parsing**: use PyYAML when available, else an indentation-agnostic
  line parser. The old hand-rolled parser required list items indented exactly
  `  - ` and silently parsed **zero profiles** for other (valid) layouts,
  producing `profile matching current_profile not found` and no auth injection.
- **Lazy init**: read the acli config + keyring on the first Atlassian request
  instead of at startup, retrying on failure — so the hook never touches the
  keyring before it's ready and a transient miss isn't cached for the process's
  lifetime.
- **Diagnostics**: step-by-step logging (never the token), optional
  `HARNX_JIRA_LOG_FILE`, a full traceback on failure, and a `/jira-auth-hook/debug`
  endpoint reporting `initialized`, `target_hosts`, and the captured `error`.
- Fall back to `ATLASSIAN_EMAIL` when the profile has no email (was producing a
  blank Basic-auth username).

#### fix(tui): only convert large pastes into attachments

Previously any multi-line paste was turned into a text attachment, which was
annoying for small pastes of just a few lines. A paste now becomes an
attachment only when it is large — more than 8 lines or more than 512
characters. Smaller multi-line pastes are inserted inline into the input.

- Line counting uses `str::lines()` so a single trailing newline does not
  inflate the count.
- Character counting uses `chars().count()`, so the limit is measured in
  characters rather than bytes (multibyte text is counted correctly).

## 0.33.2 (2026-07-09)

### Features

- add unified error handling for streaming events across LLMs (#908)
- add static remote agent catalog to cluster configuration (#929)
- achieve remote agent tool parity and fix thin-client N… (#930)
- implement remote session enumeration protocol (#938)
- wire remote control surface for agent@cluster (#915) (#956)
- add opt-in background GC for remote sessions (#960)
- implement AG-UI protocol server support (#966)
- add AG-UI follow-up features and fixes (#1005)
- Add AG-UI Phase 2 control plane to harnx-serve: a per-(agent,session) actor with a tokio::broadcast event bus, a JSON-RPC 2.0 control endpoint (`session/get|prompt|cancel`), and a subscription-style SSE endpoint that emits a MESSAGES_SNAPSHOT on join then streams live events to all subscribers (with ~15s keep-alive). Dropping an SSE connection no longer stops a run — only `session/cancel` aborts, and cancellation persists partial state. The SSE run POST now inspects only the last message and drops the previous reconcile/empty/multi-message 400s.
- Add AG-UI protocol server support to harnx-serve (content-negotiated /v1/agents tree with SSE run, session enumeration, history, and durable message ids).
- Add #984 assistant-role filtering to the `/v1/agents` server endpoint.
- Add an optional `agents:` list to NATS cluster config (`nats_servers/<cluster>.yaml`). Declared remote agents appear as `name@cluster` in `--list-agents`/shell completion, and assistant-role entries also appear in the interactive picker. Static config only — no network calls.
- Add server-side multipart attachment uploads with `cid:` reference prompt plumbing for AG-UI sessions.
- harnx-serve and the AG-UI web client now support composing and injecting pending messages while an agent run is active. The server queues prompts sent via `session/prompt` (returning `Enqueued`) and consumes them on the next tool round, emitting a `pending_message_consumed` `CUSTOM_EVENT`. The web client uses this event to clear its queued message UI indicator reliably.
- Adds opt-in background GC for remote sessions stored in NATS KV. Enable via `cleanup_remote_sessions_days` config field or `HARNX_CLEANUP_REMOTE_SESSIONS_DAYS` environment variable. When set, runs hourly to purge stale session index entries across all configured NATS clusters.
- The web client now allows uploading attachments using `assistant-ui`'s native attachment UI. Images and files are transparently uploaded and their CID references are piped through the JSON-RPC `session/prompt` mechanism to the server.
- Surface previously-silent errors in the AG-UI web UI: agents-list and sessions-list fetch failures (#983) now show inline error text, and message-send failures (#987) show an inline composer-area error.
- Add AG-UI tool approval HITL interrupt/resume flow. Tool rounds that need approval now finish with interrupt metadata on `RUN_FINISHED`, sessions expose pending interrupts on reconnect, and clients can resume with approve/deny decisions without re-asking model.
- Wire the existing web client to handle P1 tool-approval (interrupt/resume) and P2 status display



#### High-availability distributed agent execution backed by NATS JetStream.

- **Durable Persistence**: Session logs are stored as append-only streams in NATS JetStream.
- **High Availability**: Multiple workers can provide failover, using a NATS KV-based lease for single-active-worker mutual exclusion and fence tokens to prevent stale writes.
- **Thin Client Driver**: Automatic routing for `agent@cluster` agent references, separating client-side UI/tooling from backend execution.
- **Live Event Fan-out**: Real-time streaming of model chunks and status updates to multiple connected clients for multiplayer visibility.
- **Control Plane**: Remote cancellation and pending message management across the NATS cluster.
- **Security**: Support for NATS token authentication and mTLS.
- **Operations**: New `harnx worker` command, session management tools, and comprehensive HA documentation.

#### Enables remote session enumeration for NATS-backed agents in the TUI session picker, CLI `--list-sessions`, and shell completion. 

Previously, remote (`agent@cluster`) sessions were invisible to enumeration tools unless they existed in the local session directory. This change introduces a NATS KV-backed session index (`harnx_sessions`) that workers populate upon session activation and refresh during lease renewal. Clients now automatically route enumeration requests to this remote index when a remote agent is in context, with graceful degradation and timeouts to ensure local operations remain responsive even during NATS connectivity issues.

#### Wire the remote control surface for NATS-backed `agent@cluster` sessions into the TUI, mirroring existing local-session operations.

Remote sessions can now be resumed from the session picker (the picked session id is threaded into the thin-client turn instead of always starting a new session), cancelled with Ctrl+C (publishes `ControlCommand::Cancel` to the session's NATS control subject, fire-and-forget), and retracted/edited with the existing `d`/`e` keybindings (routed to the thin-client `retract_user_message`/`edit_user_message`, converting the displayed index to the JetStream user-message sequence). Local-agent execution paths are unchanged. CI now installs `nats-server` on Linux so the NATS integration tests run.

### Fixes

- prevent infinite loops and panics in scrolling widget rendering (#907)
- use leader-authoritative read for mid-turn injection decision points (#917) (#928)
- resize height cache instead of underflowing when items shrink (#952)
- don't restore the panic hook while unwinding (#954)
- surface mid-stream streaming LLM errors instead of stopping silently (#963)
- keep transcript visible after compaction (#904) (#967)
- forward EXA_API_KEY through the sandbox for the exa MCP server (#973)
- harnx-serve now maps `AgentEvent::Status` to an AG-UI `CUSTOM_EVENT` (name `status`, payload `{ "text": string }`), emitted within run boundaries, so web clients can surface agent status the way the TUI does. Previously these status updates were dropped.
- harnx-serve now streams AG-UI step, compaction, plan, status, and usage events so clients can observe turn boundaries, transcript compaction, and plan updates live.
- harnx-serve now streams AG-UI thinking events from model thought chunks and preserves assistant prose plus tool-result entries in AG-UI history snapshots for tool-call turns.
- Fix the Exa MCP server so web search works when `npx`/`node` is wrapped by a harnx sandbox. The configs previously set `EXA_API_KEY: "$EXA_API_KEY"`, but harnx does not expand `$VAR` in MCP `env:` values and the sandbox scrubs the child environment — so the server received no usable key and returned `API key must be provided`. They now use `HARNX_BASH_ENV_PASSTHROUGH: EXA_API_KEY`, which `harnx-sandbox-run` honors to forward the real host value. Also documents both footguns (literal `env:` values; sandbox env stripping) in the configuration guide, environment-variables, sandbox-run, and FAQ docs.
- Fix #985 by percent-decoding encoded agent names in AG-UI server routes.
- Fix server-mode log filter default (`harnx::serve` → `harnx`) so logs from `harnx_*` crates are captured. Correct `.env` precedence to standard dotenv semantics: the ambient/inherited environment always wins and the `.env` file only fills in variables that are not already set (previously `.env` unconditionally overrode inherited variables, silently clobbering operator-set values like `HARNX_LOG_LEVEL`). Fixes #989.
- Fix a crash where a panic in the TUI aborted the process (and dumped core) instead of exiting cleanly. Restoring the terminal's panic hook while a panic was already unwinding triggered a fatal double-panic ("panic in a destructor during cleanup"); the guard now skips hook restoration when it is dropped during unwinding, so the original panic is reported and the terminal is restored normally.
- Fix promptless session join returning empty MESSAGES_SNAPSHOT when session has persisted history (issue #959).
- Emit tool-result events to sinks for recoverable tool execution errors, so AG-UI/CLI/TUI subscribers see terminal tool-call events for failed tool runs.
- Fix infinite loop and potential panics in scrolling widget by limiting render attempts and using safe indexing.
- Fix a crash when scrolling the transcript after compaction. The scrolling widget's per-width height cache assumed the number of items only ever grows; when compaction shrank or blanked the transcript, an internal length calculation underflowed — panicking in debug builds and, in release builds, wrapping into an unbounded allocation that could exhaust memory. The cache now resizes to the current item count.
- Fix silent stop with no output when a streaming LLM response returns a mid-stream error (issue #905).
- Fix AG-UI tool approval resume handling so browser resumes can omit original prompt text, resumed batches must cover every pending interrupt, and mixed approved/deferred tool rounds preserve results for every emitted tool call.
- Release binaries now ship with line-table debug info and are no longer stripped, so crash backtraces — including the heap-guard abort trace and panic backtraces — resolve to real function names and line numbers instead of `<unknown>`. This makes crash reports from release builds actionable out of the box, at the cost of a somewhat larger binary.
- Remove `harnx --serve` from core CLI. Use standalone `harnx-serve` binary for HTTP server mode instead.
- Removed harnx-serve legacy chat-completions proxy, playground, and arena endpoints so AG-UI is sole interactive surface, while preserving configured tools for AG-UI sessions.
- Fix session-scoped AG-UI RPC routing so web prompts and cancels no longer 404.
- fix: thin client now waits for assistant reply to current NATS turn instead of returning early on transient Idle state, and returns no stale prior response on abnormal turn termination

#### fix(serve): harden multipart attachment upload against OOM/DoS

**B4 — early size enforcement**
- Add Content-Length header pre-check: reject payloads > MAX_UPLOAD_BYTES before reading body
- Stream body with cumulative size check: reject as soon as cumulative bytes exceed 20 MiB limit
- Prevents OOM from malicious/huge payloads that previously buffered fully before checking size

**B5 — executable-path upload tests**
- Add 6 tests exercising the multipart upload handler:
  - `upload_attachments_success_returns_cid_refs`: valid multipart produces cid refs, stores files
  - `upload_attachments_malformed_multipart_returns_400`: malformed multipart rejected
  - `upload_attachments_no_parts_returns_400`: no attachment fields returns 400
  - `upload_attachments_oversized_returns_413`: payload > 20 MiB returns 413
  - `upload_attachments_oversized_content_length_header_returns_413_early`: oversized Content-Length header rejected early
  - `upload_attachments_unsupported_content_type_returns_415`: unsupported MIME type returns 415

## 0.33.1 (2026-06-23)

### Fixes

- allow file-ioctl on macOS so TUIs can enter raw mode (#897)

#### Fix interactive TUIs (claude, gemini, bash readline) failing inside `harnx-sandbox-run` on macOS.

birdcage 0.8.1's default Seatbelt profile omits `(allow file-ioctl)`, which causes `tcsetattr` to return EPERM inside the sandbox. As a result, every TUI launched via `harnx-sandbox-run` (or any consumer of `harnx-sandbox-common`) silently loses raw mode: arrow keys leak as literal `^[[A`/`^[OB`, terminal DA1 responses appear in input fields, and trust/confirmation prompts become unnavigable.

birdcage's public `Exception` API only grants path/env/network exceptions — there's no surface for adding operation-level rules like `file-ioctl`, so the macOS sandbox path is now implemented in-tree as `harnx_sandbox_common::macos_sandbox::MacSandbox`. The new profile mirrors birdcage's macOS rule generation (identical deny-then-allow ordering, identical subpath escaping) with one extra line in the default header: `(allow file-ioctl)`. Linux continues to use birdcage unchanged.

## 0.33.0 (2026-06-20)

### Breaking Changes

- derive client name from filename stem and ignore in-file name field (#824)



#### Client names are now derived from the YAML filename stem instead of a `name:` field in the file contents.

- A client defined in `clients/<name>.yaml` is named `<name>` (extension stripped, verbatim — no lowercasing). For package clients the name is `<package>/<stem>`.
- The provider-default fallback (e.g. defaulting an unnamed client to `openai`) has been removed; dynamic clients created from a `provider:model` selection are still named after their provider.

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
- Add `llama-server` provider for managing local llama.cpp subprocesses over Unix domain sockets.
- Add upload-by-reference attachment encoding for the Gemini and Anthropic providers. Historical image attachments stored as `cid:` references are now uploaded once to the provider Files API (Gemini File API / Anthropic Files API) and reused across turns via an in-memory cache (keyed by content id, with expiry where the provider sets one), instead of re-inlining base64 every turn. Falls back to base64 inline content when upload is unsupported or fails. OpenAI remains base64-only because the Chat Completions API cannot reference uploaded images by file id. Backends without a Files API (Vertex, Bedrock, Ollama, etc.) continue to use base64. No change to the on-disk transcript format.
- Add `harnx info` subcommand to CLI and improve `.info` in TUI to inspect fully-rendered agent configurations and session states.
- Add automatic cleanup of inactive sessions (#847). A new opt-in config key `cleanup_inactive_sessions_days` automatically deletes inactive session transcripts and their attachments after a configurable number of days. Activity is based on filesystem mtime; unset or 0 disables cleanup. Runs once at startup and hourly thereafter in all modes (TUI, CLI, serve); best-effort and fault-tolerant.

#### Auto-whitelist Go build caches and support arbitrary `$VAR` expansion in sandbox whitelist paths.

- The bash sandbox now grants read+write (but not execute) access to `GOMODCACHE` and `GOCACHE` when those environment variables are set, and forwards both to the sandboxed process. This fixes `go build`/`go test` failing with `read-only file system` when a custom cache location is configured. Caches hold source, `.a` archives, and build logs only — no executables — so execute access is intentionally withheld.
- Sandbox whitelist arguments (`--extra-read`/`--extra-write`/`--extra-exec`/`--extra-rwx`) now expand arbitrary `$VAR` references from the environment in addition to the existing pseudo-vars (`$GIT_ROOT`, etc.). A leading `$NAME` or `$NAME/...` resolves to the environment value; unset variables are left literal. Pseudo-vars still take precedence. The home-directory exposure guard continues to apply at the call sites.
- Deduplicated the Go/toolchain default-path logic so `harnx-sandbox-run` and `harnx-sandbox-common` share one implementation. As part of this, the `.exists()` gating was dropped for toolchain env-relative paths (`CARGO_HOME`/`GOROOT`/`GOPATH`/`GOBIN` and the new cache vars): they are now whitelisted unconditionally when the variable is set, since cache directories often don't exist on first run.

#### Auto-whitelist the Homebrew install prefix in the default sandbox allowlist so Homebrew-managed tools work without manual overrides.

- The Homebrew prefix is granted read+execute (never write) by default. The location is resolved dynamically: `HOMEBREW_PREFIX` is honoured when set, otherwise a compile-time platform default is used (`/opt/homebrew` on macOS, `/home/linuxbrew/.linuxbrew` on Linux). No runtime OS detection is performed.
- Fix a `/usr/local` static-path oversight: `/usr/local` is now readable on both Linux and macOS, and `/usr/local/lib` is now executable on Linux (macOS already had it) so dynamically linked binaries can load their dylibs (#818).

#### Updated `llama-server` provider to support per-model GGUF configuration and HuggingFace auto-download.

- Models in `models[]` now specify their own `model_path`, `hf_repo`, and tuning knobs (`ctx_size`, `n_gpu_layers`, `threads`, `extra_args`, `socket_path`).
- Added support for HuggingFace auto-download via the `-hf` flag in `llama-server`.
- Model source resolution precedence: `model_path` (local) -> `hf_repo` (HuggingFace) -> model `name` as the HuggingFace repo spec.
- Multi-model support: one provider config can now serve multiple models, each in its own lazily-spawned `llama-server` subprocess.

### Fixes

- install over running binaries without ETXTBSY (#798)
- scope managers to package on async agent activation (#826) (#832)
- stop leaking unfiltered tool list into agent system prompt (#863)
- preserve whitespace-only streaming chunks (#867)
- append-mode log file (#880) + heap-usage guard for the #842 OOM (#881)
- Grant the `harnx_agent_session_history_read` tool to every bundled agent configured with a `compaction_agent`, so they can search their pre-compaction session history after a compaction.
- Remove the `inputs`/`outputs` parameters from the bash MCP tools (`bash_exec`/`bash_spawn`). The sandbox no longer narrows project roots per call — roots always get read+write+exec — fixing `cargo` build failures in sub-agents (#850). Legacy calls that still pass `inputs`/`outputs` are accepted and ignored.
- Fix an infinite retry loop in the TUI when a queued message failed to send. Errored messages are now restored as editable drafts instead of being automatically replayed.
- Add diagnostic instrumentation for the intermittent out-of-memory crash (#842). The TUI event loop now runs a low-overhead memory watchdog that, once per second, logs (at `warn`) a snapshot of process RSS, transcript item count and text size, and the event-channel backlog whenever RSS crosses a doubling threshold — plus a warning when a single tick drains an abnormal number of events (a flooding producer). Compaction now logs when it starts and finishes (with duration) and flags a compaction triggered while another is still running. These surface in the harnx log file, so the next occurrence shows whether the growth is in the transcript/event path or elsewhere. Enable logging (set a non-`off` log level; `info` captures compaction detail) to collect it.
- Simplify TUI streamed-assistant-text accumulation. Streamed text now coalesces into a single transcript block per unbroken run; an interleaving item (tool call, tool result, notice, source heading) ends the run so the following text starts a fresh block below it. This replaces the previous per-line splitting and the index-based bookkeeping (`streaming_assistant_idx`) with a single open/closed flag and a "look at the trailing item" rule, removing a fragile multi-branch loop.
- Fix `cargo xtask install` failing with "Text file busy" (ETXTBSY) when a target binary is currently running. The installer now copies to a temp file and atomically renames it over the destination, matching the old `cp -f` behaviour so install works without stopping existing harnx processes.
- Stopped appending a numbered tool summary to the agent system prompt. The summary was rendered from the agent's full, unfiltered tool set (`get_all_tools()` across every MCP server and package), so an agent in one package would have tools from other packages — e.g. `coding__*` tools listed for a `pantheon` agent — described in its prompt even though those tools were never offered to it. The list was also redundant: the model already receives every available tool as a structured definition via the API `tools` field, correctly filtered by `use_tools`.

#### Fix package agents losing their delegation tools when activated directly (#826).

When a package agent (e.g. `pantheon/atlas`) was activated through the async
`Config::use_agent` path, package managers stayed in the global scope left by `Config::init`, so every package server
was emitted with a `<package>__` prefix. Two visible symptoms resulted:

- Same-package delegation tools used `<package>__<peer>_session_prompt` instead of the bare `<peer>_session_prompt`
  its `use_tools` allow-list references, so they were filtered out and the agent
  could not delegate.
- Same-package MCP tools leaked in under both `<package>__*` and sibling-package
  namespaces (e.g. `coding__*`) instead of their bare same-package names.

The intermittency depended on which activation path ran: the synchronous
`use_agent_obj` path already scoped the managers, while the async `use_agent`
path did not. `use_agent` now mirrors `use_agent_obj` and re-scopes the managers
to the incoming agent's package before the agent's tools are snapshotted.

#### Fix two TUI rendering issues:

- Tool-use confirmation prompts (`PreToolUse` hooks returning `ask`) now render as a native ratatui modal instead of an `inquire` terminal prompt that collided with the alternate-screen TUI, producing garbled, interleaved output (#695). Answer with `y` to allow; `n`/`Esc`/`Enter` deny.
- The agent welcome banner no longer prints a dangling `v` when an agent has no `version` set — the header now reads `# agent-name` instead of `# agent-name v`.

## 0.32.5 (2026-06-10)

### Fixes

- remove side borders from transcript detail viewer (#779)
- deduplicate streamed text and repeated final message (#784)
- isolate concurrent sub-agent session prompts (#783) (#787)
- resolve package-relative agent delegation naming (#788)
- only initialize MCP servers whose tools match use_tools (#793)
- Remove the left/right borders from the transcript detail viewer so copying multi-line content no longer captures vertical `|` border characters. The top and bottom borders are retained for the title and footer separation.
- fix(mcp): only initialize MCP servers whose tools match the agent's `use_tools` selectors, so unused servers no longer connect at startup or emit spurious "failed to connect" warnings (#790)
- Fix package-relative agent resolution for delegation tools (`_session_prompt`, etc.); tool names now match the slash-free, package-relative scheme used for handoffs. Fixes #709.
- Replace the argc-based `install` task with a Rust `xtask` crate. Use `cargo xtask install` (optionally with `--debug` or a list of bin names) to build and install harnx binaries from a local checkout. The bin list is discovered automatically from cargo metadata. Fixes #792.

## 0.32.4 (2026-06-09)

### Features

- add opt-in Streamable HTTP transport for time and plans MCP servers (#706)
- improve bash exec output markdown formatting (#716)
- support project-root pseudo-vars and tilde in paths (#720)
- isolate Linux sandbox from host keyring and restore acli via proxy (#769)
- Add opt-in Streamable HTTP transport (MCP spec 2025-03-26) to the `harnx-mcp-time` and `harnx-mcp-plans` servers. Pass `--http` to serve MCP over HTTP at `/mcp` instead of stdio, with `--host` (default `0.0.0.0`) and `--port` (default `3000`) to control binding. Stdio remains the default, so existing usage is unchanged. The plans server's background cleanup loop continues to run in HTTP mode when retention is enabled.

#### Close a Linux sandbox security gap where sandboxed processes could reach the host DBus session bus and read every OS keyring secret via the Secret Service. The default exec allowlist no longer includes top-level `/run` or `/var/run` — these are replaced with a least-privilege list of specific `/run` subpaths (`systemd/resolve`, `resolvconf`, `NetworkManager`, `current-system`, `opengl-driver`, `opengl-driver-32`, `udev`), explicitly excluding `/run/user` and `/run/dbus`. The `XDG_*` environment passthrough (in both the bash MCP server and the standalone `harnx-sandbox-run` runner) is now a deny-by-default whitelist of the XDG Base Directory Specification variables (`XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_STATE_HOME`, `XDG_CACHE_HOME`, `XDG_BIN_HOME`, `XDG_DATA_DIRS`, `XDG_CONFIG_DIRS`); `XDG_RUNTIME_DIR` and desktop-session/seat variables are no longer forwarded, so DBus clients can no longer locate the session bus.

`harnx-proxy-auth` gains generic, product-agnostic primitives:

- `--load-yaml`/`--load-json`/`--load-raw <name>=<path>` — load a file at startup and expose it as the jaq variable `$<name>` in all jaq contexts (`--hook`, `--env`, `--fs`). A missing or malformed file yields `null` rather than aborting.
- `--load-exec <name>=<command>` — run a shell command at startup (`sh -c`, inheriting the proxy's host env) and expose its captured stdout as the jaq string variable `$<name>`. Any failure (non-zero exit, empty output, missing tool) yields `null`. The captured value is treated as a secret and never logged.
- `--fs <jaq>` — a transformer (like `--env`) whose output object maps paths (relative to `$temp_file_root`) to string file contents, written into a private `0700` temp dir the proxy creates and cleans up on exit/SIGTERM/SIGINT. Path traversal is rejected.
- `$temp_file_root` — a jaq binding holding the path of that temp dir (empty when no `--fs` is present).

The `coding` and `pantheon` packages' bash MCP servers use these to restore Atlassian CLI (`acli`) functionality inside the sandbox without keyring access: the proxy self-sources the real API token from the host OS keyring (`secret-tool` on Linux, `security` on macOS) via `--load-exec`, selects the active profile (the one whose `cloud_id:account_id` matches `current_profile`), synthesizes a private `jira_config.yaml` containing that profile's real `cloud_id`/`account_id` but a fixed sentinel token, points `acli` at it via `ACLI_CONFIG_DIR`, and the MITM proxy replaces the `Authorization` header with the real credentials before forwarding — only for requests to `api.atlassian.com` or the active profile's exact site, so credentials are never forwarded to unrelated `*.atlassian.net` tenants. This works from just `acli jira auth login` on the host — no `ATLASSIAN_API_TOKEN`/`ATLASSIAN_EMAIL` environment variables and no manual keyring extraction are required. `--extra-read ~/.config/acli` is no longer needed. The injection no-ops cleanly when the user is not logged in (the keyring lookup yields `null`).

#### Harden the sandbox default whitelist: directories on `PATH` or holding host-executed binaries (`~/.nvm`, `~/.cargo/bin`, `~/.pyenv`, `~/.rye`, `~/.mono`, `~/.local/share/{claude,opencode,pipx}`) are now **read+execute only**, and package-manager caches (`~/.npm`, `~/.yarn`, `~/.cargo/registry`, `~/.cargo/git`, `~/.bun/install/cache`, `~/.local/share/{pnpm,uv}`) are **read+write only**. No `$HOME` directory is granted write+execute by default. This closes a sandbox-escape vector where a compromised sandboxed process could plant a malicious executable in a writable directory that the user later runs on the host.

Privileged operations that install or self-update executables (`cargo install`, `nvm install`, `pyenv install`, `rye sync`, `pipx install`, `claude update`, `opencode` self-update) now require explicit write access — pass `--extra-rwx <path>` (or set `HARNX_BASH_EXTRA_RWX` for the bash MCP server), or run them outside the sandbox.

A custom `CARGO_HOME` now also receives the same defaults as the standard `~/.cargo`: read access to its root (for `config.toml`/credentials), read+exec for `bin`, and read+write for the `registry` and `git` download caches.

#### This release introduces project-root pseudo-variables for sandbox path configuration in `harnx-sandbox-run` and `harnx-mcp-bash`. You can now use `$GIT_ROOT`, `$GIT_COMMON_DIR`, `$NODE_PROJECT_ROOT`, `$CARGO_ROOT`, and `$GO_ROOT` in both CLI flags (`--extra-*`) and environment variables (`HARNX_BASH_EXTRA_*`).

These variables are resolved at startup against the current working directory. If you are not inside a matching project (e.g., you use `$GIT_ROOT` while not in a git repository), the path is silently skipped. For security, any path that resolves to your home directory or an ancestor of it is also dropped.

Additionally, `harnx-mcp-bash` now correctly applies the home-directory guard to all extra paths provided via flags or environment variables, matching the security behavior of `harnx-sandbox-run`.

### Fixes

- harden default whitelist with least-privilege split (#735)
- make cleanup test deterministic on Windows (#760)
- show session compaction in transcript instead of stdout spinner (#778)
- Show session compaction in the transcript instead of a stdout spinner. Previously, triggering compaction (the `.compact session` command or automatic compaction) drew a spinner directly to stdout, which corrupted the TUI input area and left an uncleared line. Compaction now emits `CompactingStarted` / `CompactingCompleted` / `CompactingFailed` session events that the TUI renders as transcript entries and the CLI renders via a managed spinner. Manual compaction also guards against running concurrently with automatic compaction.
- Fix a Windows CI flake in the `harnx-mcp-plans` cleanup test. `cleanup_deletes_stale_plan_but_keeps_fresh_plan` relied on millisecond-scale sleeps finer than Windows filesystem timestamp resolution, causing the fresh plan to be deleted too. The test now sets the stale plan's mtime explicitly via `filetime` and uses a generous retention margin, making it deterministic across platforms.
- Improve bash exec output formatting for markdown rendering in kagent (#713).
- Rewrite the "AI Agent Wrapper Scripts" section of `docs/sandbox-run.md` to use a PATH-prepended shim directory (`${XDG_DATA_HOME:-$HOME/.local/share}/harnx/sandbox-bin`). The shims are named after the real commands (`claude`, `gemini`, `node`/`yarn`/`npm`/`npx`/`pnpm`), each stripping its own directory from `PATH` before exec'ing the real tool inside a tailored birdcage sandbox, using the project-root pseudo-variables. Replaces the old `claude-sb`/`gemini-sb` recipe (#575).
- Update the `ratatui` crate to 0.30.1.

#### Fix agent handoff from a package agent resolving to the wrong agent. When a package agent (e.g. `pantheon/daedalus`) handed off a session to a same-package agent via a bare `_session_handoff` tool (e.g. `atlas_session_handoff`), the handoff incorrectly targeted the top-level `atlas` instead of `pantheon/atlas`. Handoff targets are now resolved relative to the active agent's package.

Handoff tool names are also now generated with package-namespaced, schema-valid spelling instead of containing a raw `/` (which is rejected by provider function-name schemas): same-package peers use the bare name (`atlas_session_handoff`), cross-package peers use `pkg__agent_session_handoff`, and top-level agents addressed from within a package use `__agent_session_handoff`. The engine decodes these via an exact lookup table so package and agent names containing underscores remain unambiguous.

## 0.32.3 (2026-05-29)

### Features

- add --env sentinel env vars for bash tool calls (#672)
- automate models.yaml updates via LiteLLM registry (#678)

### Fixes

- rename .changesets to .changeset so knope consumes them (#688)
- don't request roots from clients lacking the capability (#692)
- ingest LiteLLM bare-keyed first-party models (#696)
- MCP servers (`harnx-mcp-fs`, `harnx-mcp-bash`) no longer send `roots/list` requests to clients that did not advertise the `roots` capability (#690). Such clients can't answer the request, so the servers now keep their CLI-provided roots instead.

## 0.32.2 (2026-05-27)

### Features

- add automatic background cleanup of inactive plans (#656)
- add shebang support for non-bash interpreters (#659)

### Fixes

- propagate errors for invalid jq expressions in package patches (#651)
- remove duplicate gemini-3.1-flash-lite entries in provider catalogs (#663)

## 0.32.1 (2026-05-25)

### Features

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

## 0.32.0 (2026-05-13)

### Breaking Changes

- remove all default session related features and configurations (#477)

### Features

- markdown table rendering with widget architecture and render cache (#351) (#486)
- add package management system and runtime integration (#490)
- add word wrap and multi-line row support to markdown tables (#495)
- surface hook-blocked tool calls in TUI transcript (#356) (#496)
- open agent/session picker for bare .agent/.session commands (#508)
- add insert and re_replace tools (#511) (#514)
- add surgical editing and unified diff output (#516)

### Fixes

- track I/O task JoinHandle to detect unexpected subprocess exit (#71) (#488)
- sort session picker by last updated time instead of created time (#504)
- scroll history into view on first navigation press (#509)
- resolve duplicate exit_session call preventing resume hint (#522)

## 0.31.0 (2026-05-07)

### Breaking Changes

- remove all default session related features and configurations (#477)

### Features

- markdown table rendering with widget architecture and render cache (#351) (#486)

## 0.30.1 (2026-05-06)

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
