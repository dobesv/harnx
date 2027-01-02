# Agent Guide

[Documentation](README.md)

An agent combines a Markdown system prompt with model settings, tools, variables, and documents. Start with the file format, then open the reference for the behavior you are configuring.

| I want to… | Read |
| --- | --- |
| Define an agent, its variables, prompt body, and RAG documents | [Agent files and variables](agents/definition.md) |
| Design compaction and planning prompts or evaluate review judgment | [Designing agent prompts](agents/prompts.md) |
| Select tools, script mode, attachments, and session metadata tools | [Agent tools and attachments](agents/tools.md) |
| Tailor agent configuration using trusted caller principals | [Agent patches and caller tailoring](agents/patches.md) |
| Run named baseline/variant A/B experiments across agent sessions | [Agent A/B experiments](agents/experiments.md) |
| Add lifecycle hooks or tool confirmation middleware | [Agent hooks and middleware](agents/hooks-and-middleware.md) |
| Run agents, hand off work, and copy complete examples | [Using agents and examples](agents/usage.md) |
| Create child sessions, send work, wait for results, and stream progress | [Sub-agents and async delegation](agents/delegation.md) |
| Bound execution, inherit deadlines, and interpret termination results | [Run limits and sub-agent termination](agents/run-limits.md) |

## Section index

Existing section links are kept here; each link opens the topic page.

- <a id="what-is-an-agent"></a>[What is an Agent?](agents/definition.md#what-is-an-agent)
- <a id="agent-file-format"></a>[Agent File Format](agents/definition.md#agent-file-format)
- <a id="front-matter-fields-reference"></a>[Front-matter Fields Reference](agents/definition.md#front-matter-fields-reference)
- <a id="variables"></a>[Variables](agents/definition.md#variables)
  - <a id="variable-fields"></a>[Variable Fields](agents/definition.md#variable-fields)
  - <a id="how-variables-are-resolved"></a>[How Variables are Resolved](agents/definition.md#how-variables-are-resolved)
  - <a id="file-sourced-variables"></a>[File-sourced Variables](agents/definition.md#file-sourced-variables)
  - <a id="using-variables-in-prompts"></a>[Using Variables in Prompts](agents/definition.md#using-variables-in-prompts)
- <a id="built-in-variables"></a>[Built-in Variables](agents/definition.md#built-in-variables)
- <a id="prompt-body"></a>[Prompt Body](agents/definition.md#prompt-body)
  - <a id="compaction-prompt-design"></a>[Compaction Prompt Design](agents/prompts.md#compaction-prompt-design)
  - <a id="planning-prompt-design"></a>[Planning Prompt Design](agents/prompts.md#planning-prompt-design)
    - <a id="evaluating-planning-changes"></a>[Evaluating Planning Changes](agents/prompts.md#evaluating-planning-changes)
  - <a id="evaluating-review-judgment"></a>[Evaluating Review Judgment](agents/prompts.md#evaluating-review-judgment)
- <a id="tools"></a>[Tools](agents/tools.md#tools)
  - <a id="syntax"></a>[Syntax](agents/tools.md#syntax)
  - <a id="examples"></a>[Examples](agents/tools.md#examples)
  - <a id="shell-execution-tools"></a>[Shell Execution Tools](agents/tools.md#shell-execution-tools)
  - <a id="script-mode-tools-bash_tools"></a>[Script Mode Tools (`bash_tools`)](agents/tools.md#script-mode-tools-bash_tools)
    - <a id="configuration-and-semantics"></a>[Configuration and Semantics](agents/tools.md#configuration-and-semantics)
    - <a id="execution-environment"></a>[Execution Environment](agents/tools.md#execution-environment)
  - <a id="skills"></a>[Skills](agents/tools.md#skills)
  - <a id="shared-tool-instructions"></a>[Shared Tool Instructions](agents/tools.md#shared-tool-instructions)
  - <a id="attachment-tools"></a>[Attachment Tools](agents/tools.md#attachment-tools)
  - <a id="session-metadata-tools"></a>[Session Metadata Tools](agents/tools.md#session-metadata-tools)
- <a id="agent-patches-patches"></a>[Agent Patches (`patches`)](agents/patches.md#agent-patches-patches)
  - <a id="configuration"></a>[Configuration](agents/patches.md#configuration)
  - <a id="how-patches-run"></a>[How Patches Run](agents/patches.md#how-patches-run)
  - <a id="invariants-and-runtime-state"></a>[Invariants and Runtime State](agents/patches.md#invariants-and-runtime-state)
  - <a id="validation-and-fail-closed-behavior"></a>[Validation and Fail-Closed Behavior](agents/patches.md#validation-and-fail-closed-behavior)
  - <a id="filter-termination-and-determinism"></a>[Filter Termination and Determinism](agents/patches.md#filter-termination-and-determinism)
  - <a id="example-role-based-tool-tailoring"></a>[Example: Role-Based Tool Tailoring](agents/patches.md#example-role-based-tool-tailoring)
  - <a id="where-caller-principals-come-from"></a>[Where Caller Principals Come From](agents/patches.md#where-caller-principals-come-from)
  - <a id="caveats-and-boundaries"></a>[Caveats and Boundaries](agents/patches.md#caveats-and-boundaries)
  - <a id="rolling-upgrades-and-fleet-deployment"></a>[Rolling Upgrades and Fleet Deployment](agents/patches.md#rolling-upgrades-and-fleet-deployment)
- <a id="agent-ab-experiments-experiment"></a>[Agent A/B experiments (`experiment`)](agents/experiments.md)
  - <a id="configuration-experiment"></a>[Configuration](agents/experiments.md#configuration)
  - <a id="enrollment-and-sticky-lifecycle"></a>[Enrollment and Sticky Lifecycle](agents/experiments.md#enrollment-and-sticky-lifecycle)
  - <a id="composition-validation-and-failures"></a>[Composition, Validation, and Failures](agents/experiments.md#composition-validation-and-failures)
  - <a id="sub-agent-inheritance-and-agent-handoffs"></a>[Sub-Agent Inheritance and Agent Handoffs](agents/experiments.md#sub-agent-inheritance-and-agent-handoffs)
  - <a id="inspecting-assignments-and-telemetry"></a>[Inspecting Assignments and Telemetry](agents/experiments.md#inspecting-assignments-and-telemetry)
  - <a id="rollout-mixed-version-quota-caveat-and-recovery"></a>[Rollout, Mixed-Version Quota Caveat, and Recovery](agents/experiments.md#rollout-mixed-version-quota-caveat-and-recovery)
- <a id="documents-rag"></a>[Documents (RAG)](agents/definition.md#documents-rag)
- <a id="tool-middleware-and-confirmation"></a>[Tool middleware and confirmation](agents/hooks-and-middleware.md#tool-middleware-and-confirmation)
- <a id="hooks"></a>[Hooks](agents/hooks-and-middleware.md#hooks)
  - <a id="configuration-1"></a>[Configuration](agents/hooks-and-middleware.md#configuration-1)
  - <a id="hook-fields"></a>[Hook Fields](agents/hooks-and-middleware.md#hook-fields)
  - <a id="top-level-hook-settings"></a>[Top-level Hook Settings](agents/hooks-and-middleware.md#top-level-hook-settings)
  - <a id="merge-behavior"></a>[Merge Behavior](agents/hooks-and-middleware.md#merge-behavior)
- <a id="using-agents"></a>[Using Agents](agents/usage.md#using-agents)
  - <a id="from-the-command-line"></a>[From the Command Line](agents/usage.md#from-the-command-line)
  - <a id="from-the-tui"></a>[From the TUI](agents/usage.md#from-the-tui)
  - <a id="inline-prompt"></a>[Inline Prompt](agents/usage.md#inline-prompt)
- <a id="agent-handoffs"></a>[Agent Handoffs](agents/usage.md#agent-handoffs)
- <a id="sub-agents--agent-delegation"></a>[Sub-Agents & Agent Delegation](agents/delegation.md#sub-agents--agent-delegation)
  - <a id="nats-based-session-model"></a>[NATS-Based Session Model](agents/delegation.md#nats-based-session-model)
  - <a id="child-session-metadata-writes"></a>[Child-Session Metadata Writes](agents/delegation.md#child-session-metadata-writes)
  - <a id="child-session-metadata-reads"></a>[Child-Session Metadata Reads](agents/delegation.md#child-session-metadata-reads)
  - <a id="sub-agent-tool-result-marker"></a>[Sub-Agent Tool Result Marker](agents/delegation.md#sub-agent-tool-result-marker)
  - <a id="async-delegation-send-wait-and-bounded-load"></a>[Async Delegation: send, wait, and bounded load](agents/delegation.md#async-delegation-send-wait-and-bounded-load)
  - <a id="run-limits--sub-agent-termination"></a>[Run Limits & Sub-Agent Termination](agents/run-limits.md#run-limits--sub-agent-termination)
    - <a id="delegation-parameters-and-policy-precedence"></a>[Delegation Parameters and Policy Precedence](agents/run-limits.md#delegation-parameters-and-policy-precedence)
    - <a id="runtime-owned-deadlines--worker-enforcement"></a>[Runtime-Owned Deadlines & Worker Enforcement](agents/run-limits.md#runtime-owned-deadlines--worker-enforcement)
    - <a id="result-envelope-on-limit-reached"></a>[Result Envelope on Limit Reached](agents/run-limits.md#result-envelope-on-limit-reached)
    - <a id="tool-local-continuation-advice"></a>[Tool-Local Continuation Advice](agents/run-limits.md#tool-local-continuation-advice)
    - <a id="system-boundaries-and-operational-invariants"></a>[System Boundaries and Operational Invariants](agents/run-limits.md#system-boundaries-and-operational-invariants)
    - <a id="current-run-timing-notices"></a>[Current-Run Timing Notices](agents/run-limits.md#current-run-timing-notices)
  - <a id="live-event-streaming-for-user-interfaces"></a>[Live Event Streaming for User Interfaces](agents/delegation.md#live-event-streaming-for-user-interfaces)
  - <a id="passing-attachments-to-sub-agents"></a>[Passing Attachments to Sub-Agents](agents/delegation.md#passing-attachments-to-sub-agents)
  - <a id="returning-files-with-canonical-cid-urls"></a>[Returning Files with Canonical cid: URLs](agents/delegation.md#returning-files-with-canonical-cid-urls)
- <a id="examples-1"></a>[Examples](agents/usage.md#examples-1)
  - <a id="simple-assistant"></a>[Simple Assistant](agents/usage.md#simple-assistant)
  - <a id="code-assistant-with-tools"></a>[Code Assistant with Tools](agents/usage.md#code-assistant-with-tools)
  - <a id="agent-with-file-sourced-variables"></a>[Agent with File-sourced Variables](agents/usage.md#agent-with-file-sourced-variables)
  - <a id="agent-with-documents"></a>[Agent with Documents](agents/usage.md#agent-with-documents)
  - <a id="dynamic-variables-in-prompts"></a>[Dynamic Variables in Prompts](agents/usage.md#dynamic-variables-in-prompts)
  - <a id="detecting-environment-specific-tooling"></a>[Detecting Environment-Specific Tooling](agents/usage.md#detecting-environment-specific-tooling)
- <a id="creating-attachments"></a>[Creating attachments](agents/tools.md#creating-attachments)
