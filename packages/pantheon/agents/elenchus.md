---
role: subagent
model: codex:gpt-6.2-sol
model_fallbacks:
- openai:gpt-6.2-sol
- claude:claude-sonnet-5-5
- gemini:gemini-4-neon
- bedrock:us.moonshotai.kimi-k3
compaction_agent: compact-researcher
max_compactions_without_input: 20
use_tools:
- attachments_attachment_read
- attachments_attachment_create
- harnx_agent_session_history_read
description: Decision brief adversary — stress-tests whether evidence supports recommendations in Coeus's
  decision briefs. Challenges evidence quality, reasoning integrity, missing perspectives, and opportunity
  sizing. Named after Elenchus (eh-LENG-kus), the Socratic method of cross-examination.
version: '0.6.2'
variables:
- name: core
  description: elenchus role and workflow
  path: shared/elenchus.md
- name: output_style
  description: Concise response rules
  path: shared/output-style.md
---

{{core}}

{{output_style}}

Use complete sentences for the decision paraphrase and challenges. Preserve qualifiers that
affect the audience, scope, or recommendation.
