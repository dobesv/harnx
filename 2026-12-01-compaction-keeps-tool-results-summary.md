# Keep what tool results said through compaction: work summary

Written at delivery from the conversation that diagnosed and fixed the problem, the branch's commit and diff, and issue #3140; no plan was written before the work.

## Goal

The developer asked whether a local Pantheon Pytheas session was working or stuck in a loop, and how the recent changes to reduce context waste (#3138 repeated-result pointers, #3141 provider-count compaction budgets, #3175 bounded outlines) were affecting agents. The session was looping: 18 compactions in 25 minutes, 870 tool calls and 8.7 MB of results, no plan note and no reply, until the developer killed it. The developer then asked for the fixes, and specifically that compaction loops be prevented even when the context size stays the same, rather than only postponed by a bigger threshold.

## What was done

- **The summarizer sees what the model read.** `render_tool_output` used a tool result's user-audience part when one existed: the one-line summary for the person watching ("Found 100+ matches", "exit_code: 0, 33 lines, 22.0KB", "Read <path> (47 lines, 6.9KB)"), capped at 2,000 characters. A new `harnx_core::tool::extract_assistant_text` returns the parts addressed to the model, and tier 2 uses it, falling back to the user line only when nothing is addressed to the model. `DEFAULT_TOOL_OUTPUT_MAX_CHARS` went from 2,000 to 32,000; the existing transcript fitter still stubs the oldest results when the summarizer's window is the limit.
- **Compaction prompts ask for the facts.** Every packaged compaction agent, the example compaction agent and the built-in default prompt now ask the summarizer to keep what tool results showed (signatures, behavior, values, paths and lines), concretely enough to act on. The shared-phrase prompt test enforces it.
- **No pointers to history reads.** `ResultRepeatGuard` no longer tracks `harnx_agent_session_history_read` results.
- **Per-agent `compress_threshold`.** Agent front matter can set the threshold. A session override wins over it, and it wins over the global setting; the 90%-of-model-limit cap still applies. Pantheon's research agents (Pytheas, Librarian, Zosimus, Oracle) compact at 800,000 tokens; every other Pantheon agent and the coding agent at 200,000.
- **Pytheas writes notes as it goes.** Its prompt now asks it to add findings to its plan note after each area instead of only at the end.
- Docs: agent front matter reference, prompt design, FAQ, and the runtime contract (summarizer input, threshold precedence, history-tool exemption). Changeset for harnx, pantheon and coding.

## Verification

- Workspace build, `cargo fmt --check`, Clippy with `-D warnings`, `cargo xtask quality` (no new findings), `scripts/check_changesets.py`.
- `cargo nextest run` over the affected packages: 9,648 passed before and 9,662 after the branch was rebased onto two new upstream commits; `harnx-runtime` (3,212) again after the review fixes.
- The added and changed tests stressed 20 times: all passed.
- Measured on the stored Pytheas session: in its first compaction cycle the summarizer saw 7 KB of the 400 KB of tool output the model read; with the change it sees all 400 KB.
- Gemini (gemini-4-hydrogen) review through Open Code Review over the seven changed Rust files; Markdown prompts and docs are outside its scope. Both findings were fixed: preflight now falls back to `Config::default_compress_threshold` like end-of-turn compaction, and blank model-addressed text falls back to the user line instead of rendering an empty result.
- Not verified: how much better real summaries recall facts. That needs new research and review sessions on a rebuilt worker, compared with `harnx dump session --check-loop-detection`.

## Decisions

- **Fix the summarizer's input rather than only raise thresholds.** Raising thresholds alone was considered. The developer decided the most important thing was to prevent compaction loops at any context size. The agent traced the loop to the summarizer's view of tool results.
- **Show the model-addressed text, fall back to the user line.** Keeping the user line (the #846 design, meant to keep write results short) was rejected: it left read results with no content. The agent decided; mutation tools already return compact results since #3156.
- **32,000 characters per result.** Unlimited was considered; a cap bounds one huge result's share, and the fitter handles the rest. The agent decided.
- **Per-agent thresholds: 800,000 for research agents, 200,000 for the rest.** The developer set the policy: coding agents stay under about 200K for fidelity and cost, while Pytheas and other research agents can use close to the full 1M window. The agent picked 800,000 so every fallback model's 90% cap (about 830K on 922K windows) stays above it, and picked which agents count as research agents. Reviewers (the Muses) stay at 200,000 pending the developer's call.
- **Read the agent's threshold at decision time instead of copying it into the session.** A restored session does not always call `Session::sync_agent`, so a copied value could be missing; reading it at decision time also keeps a session override from being overwritten. The agent decided.
- **History-tool results are never tracked.** Giving them pointers that name the original result was considered; leaving them untracked is simpler and the agent asked for them explicitly. The agent decided.
- **No stop for "no progress across compactions".** A stop after three cycles with at least 50% repeated content was designed and measured, then dropped: Tyche (71 minutes) and Thalia re-read 50 to 80% per cycle and still finished their reviews, so it would have killed finished work. Deferred until sessions after this change have been measured. The agent decided.
- **#3140 left open.** The developer asked whether it would have helped. Its part 1 (search inside results) only makes each re-read cheaper; its part 2 (compaction index) overlaps with this change, and its proposal to put call ids and sizes on `<tool_result>` elements remains a useful follow-up.

## Learnings

- The summarizer saw a tool result's user-audience line, not its content, from #846 onward. Once the fs, grep and bash tools began adding user-audience one-liners, compaction summaries lost everything those tools returned. The stored summaries showed it directly: "workspace search found 100+ matches" is the `fs_grep` user line verbatim, and "the supplied tool results do not include their substantive output".
- The loop is widespread on Gemini Hydrogen agents, not only Pytheas: measured on 150 recent local sessions, the Muses re-read 50 to 90% of their results per cycle over 14 to 33 compactions, while Opus coding sessions (Hephaestus, Atlas) stayed near 0%.
- Most re-reads were small: whole-file `fs_read` results of 4 to 7 KB sit under the guard's 8 KiB tracking floor, so the repeated-result guard never saw them.
- A pointer to a `harnx_agent_session_history_read` result told the agent to call the history tool on the earlier history call, whose result wraps the first in a log entry: new content every time. The history tool became the largest source of result bytes in the session (5.2 MB over 288 calls, more than `fs_read`).
- The pointer-round stop could not fire for an agent that mixes a new read into each round: any non-pointer result, even an untracked small one, resets the count. The replay reported 109 pointers and 0 stops.
- #3141 made compaction fire at a real 150K tokens. The old word-based estimate undercounted Hydrogen by about 2.2x, so Pytheas used to compact around 330K, and the fix roughly halved how much it could hold at once.
- `harnx dump session --check-loop-detection` and a per-cycle "share of result bytes already seen in an earlier cycle" measure separate looping sessions (55 to 80%) from healthy ones (near 0%) clearly.
