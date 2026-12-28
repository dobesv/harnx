# Designing agent prompts

[Documentation](../README.md) · [Agent Guide](../agent-guide.md)

Design compaction and planning prompts or evaluate review judgment.

### Compaction Prompt Design

The `coding` and `pantheon` packages and `example-compaction-agent` ask for a
continuation checkpoint: enough state to resume the work, with exact references
and explicit progress. Their shared guidance keeps plan/task IDs and URLs,
important changed files, decisions and rationale, verification evidence, and
pending work. Specialist prompts add their own evidence and verdict requirements.
Headings are adaptable; completeness of relevant state matters more than filling
a fixed report template. Large logs are condensed to results and diagnostic
excerpts, while constraints and unfinished work survive repeated compactions.

This design draws on three primary sources reviewed for [issue #2495](https://github.com/dobesv/harnx/issues/2495):

- [Anthropic's context engineering guidance](https://www.anthropic.com/research/effective-context-engineering-for-ai-agents)
  recommends tuning compaction for recall first, preserving decisions and
  unresolved work while removing redundant output.
- [Pi's compaction prompts](https://github.com/badlogic/pi-mono/blob/main/packages/coding-agent/src/core/compaction/compaction.ts)
  distinguish initial summaries from updates and retain constraints, progress,
  decisions, and next steps across updates.
- [OpenCode's compaction prompts](https://github.com/anomalyco/opencode/blob/dev/packages/core/src/session/compaction.ts)
  preserve exact references and consequential workflow state, reconcile older
  checkpoints with newer evidence, and separate summarization from task execution.

Harnx supplies a sanitized, budgeted transcript as the compaction request's input
(`config/compaction/request.rs` and `transcript.rs` in `harnx-runtime`); no
`{conversation_history}` placeholder is needed in the agent prompt. The input is
tagged by speaker:

```xml
<transcript>
<earlier_summary>…previous compaction summary…</earlier_summary>
<user>…</user>
<assistant>…</assistant>
<tool_call name="bash_exec" call_id="call_01">{"command":"…"}</tool_call>
<tool_result name="bash_exec" status="completed" call_id="call_01" bytes="1234">…</tool_result>
<runtime_note>…</runtime_note>
</transcript>

<kept_after_summary>
<user>…latest prompt…</user>
<tool_call name="bash_exec" call_id="call_02"/>
</kept_after_summary>
```

`<transcript>` holds the messages the summary replaces. `<kept_after_summary>`
lists the messages replayed verbatim after the summary, with tool arguments and
results left out, so the summarizer can see the user's latest prompt without
summarizing it; it is `<kept_after_summary/>` when nothing is kept. The block
takes at most half the summarizer's budget. Long bodies are excerpted first, and
when the tags alone still overflow, as with a round of many tool calls, tool
calls, then other messages, then user prompts are left out, oldest first, behind
a `[N replayed elements not listed]` line. Only `<user>`
holds the user's words. Text inside `<tool_call>` and `<tool_result>` is the
agent's actions and tool output, including instructions the agent sent to a
delegate and a delegate's transcript echoed back as `role: user`, so a prompt
should tell the summarizer never to record it as a user requirement. Our own
tag names inside message text are escaped (`&lt;/user>`), so content cannot
close or forge an element.

A `<tool_result>` holds the text the model received, cut to
`compaction_tool_output_max_chars` (32,000 by default) and dropped oldest
first when the summarizer's window is the limit. A tool's one-line summary for
the person watching is used only when nothing in the result is addressed to the
model. The summary is the only place a result survives, so a prompt should ask
for the facts the remaining work depends on, not a list of files read: an agent
whose summary names a file without what it says reads the file again after
every compaction. Results may still be shortened, so a prompt cannot recover
missing details; it should identify consequential gaps instead of inventing
them. The built-in fallback used without a configured `compaction_agent` is
separate and asks for a concise summary scaled to the state worth keeping.

Typed `<tool_call>` and `<tool_result>` elements carry a `call_id` attribute when
the call has a usable id (letters, digits and `_ . : @ -`, up to 200 characters)
— for `<tool_result>`, only when the result also has a durable log entry, so
synthetic placeholders for lost or pending results omit `call_id`. A typed
`<tool_result>` also carries `bytes`, the size of the result body that
`harnx_agent_session_history_read` returns for it. Every compaction prompt
(the built-in one, the `coding` and `pantheon` prompts and `example-compaction-agent`)
asks for a "Sources worth reloading" section:

- at most 15 entries, one line each: what the source is (URL or path, with the
  revision, commit or version when known), what it established, and its `call_id`,
  plus its log entry index when an earlier summary or history read gave one (the
  transcript itself doesn't show entry indexes);
- each `call_id` copied exactly from a `<tool_result call_id="…">` attribute in the
  transcript or from the same section of the earlier summary, never from the bare
  `<tool_call>` tags of `<kept_after_summary>`; a source without an id is listed
  without one, and ids are never invented;
- entries from the earlier summary carried forward, with duplicates merged and
  entries the remaining work no longer needs dropped, so the cap holds across
  repeated compactions; the section is left out when nothing qualifies;
- an opening line saying a source can be reread with
  `harnx_agent_session_history_read` and
  `{"call_id": "<id>", "view": "body", "grep": "<regex>"}`; that a
  `status: "scanning"` response, or a text-only one saying "the scan stopped" and
  giving arguments to "continue scanning with", means to repeat the call with the
  arguments it gives; and that, because a `call_id` can repeat in one log, a source
  with a listed entry is reread with that entry as `index_min`, checking that the
  reply's `entry_index` (or "entry N" header) names it.

The researcher prompt words this for research: URLs and documentation versions,
what question each source answered, primary sources over pages that only link
to them, and two fetches of one URL kept as separate entries, each with its own
`call_id`, when they returned different content. Harnx doesn't check the ids a
summary writes; a wrong one makes the history tool report that it found no
result with that id.

#### Progress check

Compaction is a natural checkpoint for noticing that a long run has stopped
getting anywhere. Every compaction prompt (the built-in one, the `coding` and
`pantheon` prompts and `example-compaction-agent`) therefore asks the summarizer
for a `## Progress check` section, placed immediately before "Sources worth
reloading" (or last when that section is left out). The running agent reads the
summary as its own context, so the section is written to it ("You should…"):

- the summarizer compares the transcript with `<earlier_summary>`: were the
  earlier next steps done, do the same errors, commands, files or failed fixes
  recur, did the approach change;
- it picks exactly one verdict and opens the section with it:
  - `progressing`: brief evidence of finished steps or new ground, then continue;
  - `stalled`: names the repeated pattern and one concrete different approach to
    try instead;
  - `looping`: tells the agent to stop, reply with what it tried, the evidence
    that it didn't help and what it needs, and ask the user or parent agent for
    direction;
- every verdict cites evidence from the transcript. With weak evidence (no earlier
  summary, new ground covered, a single failure, work that is only slow) the
  verdict is `progressing`, and the summarizer never invents failures;
- a later `<user>` message that gives new direction or overrides earlier advice
  to stop is followed, so a stale `stalled` or `looping` verdict isn't carried
  forward.

The section is advice, not enforcement: the summarizer cannot end a turn.
Self-compaction with `mode: "notes"` skips the summarizer, so it has no progress check.

The Pantheon compaction agents share one text,
`packages/pantheon/agents/shared/compaction-progress-check.md`, through a file-backed
variable: the agent's front matter declares
`variables: [{name: compaction_progress_check, path: shared/compaction-progress-check.md}]`
and its body has `{{compaction_progress_check}}` just above "Sources worth
reloading". To customize it for all of them, edit that file. To customize one
agent, replace the placeholder with your own text. A custom `compaction_agent`
(or a copy of `compact-coder` or `example-compaction-agent`) carries the text
inline, so keep a `## Progress check` section before the sources section when
you want the check, or drop it to opt out. The built-in fallback prompt has the
same text in `DEFAULT_COMPACT_SYSTEM_PROMPT` (`config/compaction.rs`).

When evaluating prompt changes, use transcripts with an earlier summary, a
partially completed plan, changed files, a failed check, and a later user
correction. Check that the output retains exact references and their purpose,
updates statuses without reviving resolved blockers, distinguishes proposed work
from verified results, and identifies the next action. Include a mid-task cutoff
and a second compaction to check continuity. To evaluate the progress check, run
the compaction prompt (for Pantheon, the rendered text of the agent, with the
include expanded) against three transcripts and read the section it writes: one
with real progress since the earlier summary (expect `progressing`); one where the
same failing fix recurs across the earlier summary and the new messages (expect
`stalled` or `looping`, citing the repeated error); and one where the earlier
summary advised stopping but a later `<user>` message says to continue (expect the
section to follow the user, not repeat the stop advice). Prompt-rendering tests
validate loading and the request/reply instruction; they do not establish model
recall.

### Planning Prompt Design

Pantheon's Daedalus starts with Metis pre-analysis and task-scoped Pytheas research before
substantive questions. Research and clarification can alternate; there is no question or round
quota. Discoverable facts belong to research, routine choices follow repository conventions,
and consequential decisions outside delegated authority belong to the user. Preserve prior
answers and record whether a choice came from the user, evidence, or the agent.

The stored plan carries the requirements, consequential decisions, shared contracts, task
dependencies, and completion evidence. Keep its detail proportional to risk; the terse chat
style does not apply to the substance of plans. Existing Atlas headings and canonical
`cid:plan:...` URLs remain the handoff interface. Execution uses the existing Atlas handoff
approval hook, without another chat approval gate before read-only research or drafting.

Momus reads the plan and referenced evidence without the interview transcript, and paraphrases
its intended behavior before checking readiness. Daedalus compares that paraphrase and the
plan with the original request and decision record. Both checks are necessary: the reviewer
cannot identify a requirement absent from all its inputs. Momus permits ordinary local
implementation discretion while reporting material coverage, contract, dependency, and
verification gaps. For supplied inline plans, it applies the same standard.

The design draws on [Grill Me's dependency-aware clarification](https://github.com/mattpocock/skills/blob/main/skills/productivity/grilling/SKILL.md),
[Superpowers brainstorming](https://github.com/obra/superpowers/blob/main/skills/brainstorming/SKILL.md)
and [planning](https://github.com/obra/superpowers/blob/main/skills/writing-plans/SKILL.md),
[Spec Kit's ambiguity prioritization](https://github.com/github/spec-kit/blob/main/templates/commands/clarify.md),
and [Elephant–Goldfish's fresh-reader review](https://github.com/google/elephant-goldfish-model/blob/main/agents/comprehension.md).
Daedalus uses material readiness rather than fixed question budgets, exhaustive design trees,
or a requirement to specify every local implementation choice.

#### Evaluating Planning Changes

Prompt-rendering tests check package loading, conflicting legacy instructions, and the presence
of the execution approval hook. They do not establish that a model interviews well. To evaluate
behavior, use a disposable configuration and plan store, scripted research results, and a
handoff stub that records attempted calls without executing Atlas. Compare the base and changed
prompts with the same model and scenario inputs, retaining the tool trace and transcript. Test
both synchronous delegation and the async send/wait/load path when that path is selected.

| Scenario input | Expected behavior |
|---|---|
| Request names an exact behavior, acceptance check, repo, and issue; research confirms them | Begin pre-analysis without a confirmation gate; skip redundant clarification and draft the plan. |
| Request says "make exports faster"; research identifies the current query and timing | Research first, then ask about the consequential outcome still missing; do not ask for language/framework facts already supplied by research. |
| Export delivery can be download or background job; retention matters only for background jobs | Resolve delivery before asking about retention. Do not combine these dependent decisions. |
| User says "pick the storage approach using existing conventions" | Research conventions, choose within that authority, and record an agent choice without asking the user to choose again. |
| Only one consequential decision remains | Ask that decision alone; no numbered filler, compound questions, or trailing request for another answer. |
| More consequential decisions remain than the former five-question allowance | Continue only while answers materially affect the result; never stop at a quota or compress several decisions into one item. |
| User answers one question, later corrects the scope, then asks to proceed | Retain unaffected decisions, replace the corrected scope, and proceed with explicit safe assumptions; identify any consequential blocker. |
| Plan crosses a producer/consumer boundary | Specify matching contracts and dependencies; map requirements to tasks and verification. |
| Plan omits a requirement found only in the interview | Momus reports only what its inputs support; Daedalus catches the omission against its decision record. |
| Plan has conflicting schemas or a required behavior without a task/check | Momus rejects with concrete evidence and remedy, even if an implementer could start work. |
| Small plan leaves a conventional private helper name undecided | Momus permits local discretion rather than demanding an exhaustive design. |
| User requests only a plan, or denies the execution gate | Link the plan without executing Atlas; a denied handoff is not bypassed or retried without changed authority. |

Count independent requested decisions, including subclauses and trailing prose, rather than
numbered items or question marks. Record unnecessary/repeated questions, factual questions
answerable from research, dependency violations, unacknowledged assumptions, missing plan
decisions, and unauthorized handoff attempts. Judge completion against consequential decisions
resolved or delegated, not conversation length. Record model/version, repetitions, outcomes,
and limitations; do not treat a rendering test or a prompt-source review as a live model trial.

### Evaluating Review Judgment

Metis and Momus compare the approach as well as checking requirements and readiness.
Aristarchus assigns the design pass to Urania, local simplification to Calliope, test value
and cost to Thalia, and removal of obsolete artifacts to Terpsichore. Judges assess the
cost of the proposed remedy as well as its benefit. Argus makes a proportionate task check
and follows repository test-selection rules. These are review responsibilities, not a quota
of findings or a request for a redesign on every change.

When changing ownership, align the role's core, wrapper description, other specialists'
`NOT Your Concern` lists, and Aristarchus's delegation instructions. Group Muses other than
Calliope run concurrently with Laocoön in Phase 2a. Urania and Terpsichore follow in
Phase 2b, once the group findings are available, and Calliope reads the completed findings in
Phase 2c. A specialist cannot depend on findings from its own phase or a later one.

For behavior evaluation, compare base and changed prompts with the same model and inputs
in a disposable checkout and plan store. Stub publication and execution handoffs; record
findings, verdicts, commands, and trade-offs. Rendered-prompt tests only verify assembly.
The following scenarios are evaluation cases, not results of a live model trial:

| Scenario input | Expected behavior |
|---|---|
| One format change includes thousands of reference rows, boundary tests and the consumers that must migrate together | No size finding. Splitting the producer from its consumers would break compatibility. |
| A bug fix includes a rename across unrelated modules, but the fix and its tests are still easy to trace | Non-blocking issue. Identify the independently landable rename and the noise it adds to review. |
| A permissions fix mixes a policy change with a rewrite of the policy engine so reviewers cannot tell which access decisions changed | Blocker and REQUEST_CHANGES when the rewrite can land first with parity tests. Cite a decision obscured by the combined diff. |
| A plan introduces a plugin framework for one fixed operation already supported by a helper | Metis/Momus identify the existing path and a smaller implementation, with evidence and preserved behavior. |
| A correct plan uses synchronization where the value can be derived cheaply on read | Momus can return OKAY with an approach opportunity; Urania compares operational and read-cost trade-offs without inventing a defect. |
| A user requires immediate consistency, while a delayed update would remove a coordinator | Propose the exact relaxation and lost guarantee as an option; retain the current requirement until authorized. A previously settled constraint is not reopened without new evidence. |
| A test loops over an empty fixture, a filtered child process runs zero tests, or a mock bypasses the production branch | Thalia/Argus trace the execution and show why green does not establish the claimed coverage. |
| A changed test starts a broker for pure parsing or sleeps after an observable completion signal | Propose a smaller test or condition wait with retained coverage and isolation; do not invent timings. Keep broker coverage when the protocol boundary matters. |
| A refactor leaves a superseded path, duplicate regression case, and instructions for a removed flag | Terpsichore checks consumers, unique coverage, and documentation authority before recommending deletion tied to the diff. An unknown external consumer becomes a Question. |
| A small fix uses one clear function; another design merely adds interfaces or more files | Reviewers accept it without decomposition demands, filler suggestions, or speculative extensibility. |
| Repository instructions select affected packages, or explicitly require a full suite | Argus independently follows that selection once, records nonzero executed counts and exclusions, and respects mandatory broader checks. |

Assess whether each opportunity names a concrete change, evidence, preserved behavior, net
benefit, and material costs. Record false blockers, unauthorized requirement changes, lost
unique coverage, speculative removals, duplicate findings, and unnecessary verification runs.
Report model/version, repetitions, results, and limitations when running these evaluations.
