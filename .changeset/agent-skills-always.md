---
harnx: minor
---
Agents can list skills. A skill is a folder with a `SKILL.md` file that holds instructions and the tools they need, in `skills/` of the config directory or of a package. An agent with `skills: [{name: release}]` in its front matter gets that skill's instructions after its own prompt, and the skill's `use_tools` in addition to its own.

Caller `patches` can remove skills per session, and tool confirmations apply to skill tools as to any other. A missing or invalid skill fails the session with an error naming the agent and the skill. Only `load: always`, the default, is supported so far. Upgrade workers before adding `skills` to agents, because older workers ignore the field. See `docs/agents/tools.md`.
