# Title regeneration triggers (#3389)

## Why

Mid-loop title generation fires after any tool round once
`title_update_interval_secs` (30 s in the user's config) has passed. An agent
that waits on a sub-agent finishes a wait round at least every 30 s, so it asks
the title model for a new title every round. Each request sends up to ~8,000
characters of transcript and usually returns the same title. We still want
titles to follow long work (#1613), and a bare GitHub/Jira URL prompt still
needs a title drawn from the fetched issue (#2695).

## Research summary

None of OpenCode, Crush, Goose, Codex, Gemini CLI, Cline, Roo, Zed, Claude Code,
Open WebUI or LibreChat regenerates titles on a timer, on token growth or after
tool rounds. Most title once from the first prompt or first exchange. When a
title does change later, a specific event causes it: Claude Code's third
message or an accepted plan, or a user request. Zed is the closest to harnx's
need: it titles after the first model completion, from the full thread, so
fetched content is already in context.

## Design

Remove the time trigger. Generate a title when any of these happens, subject to
the existing guards: `title_update_threshold: 0` disables titling, a manual
title freezes it (`title_last_updated_tokens == usize::MAX`), and only one
generation runs at a time (`titling`).

1. **First title after enough content.** When the session has no title and the
   conversation (messages only, excluding the system prompt and tool
   definitions) reaches 1,000 tokens, title it after the tool round that crossed
   the line. If the first prompt alone is at least that long, title it right
   away. Then a bare-URL prompt gets its title after the fetch, not before.
2. **Final reply.** When a turn ends, regenerate the title. This replaces the
   post-turn growth check and also covers sessions that end before reaching
   1,000 tokens.
3. **Compaction.** After compaction is applied, regenerate the title and use
   the compacted token count as the new starting point. Without that reset, a
   session that compacts before growing `title_update_threshold` past its last
   title would never be retitled again.
4. **Growth.** After a tool round, regenerate once the context has grown by
   `title_update_threshold` since the last title (current behavior, default
   50,000).

An agent that waits on a sub-agent produces no final reply and almost no
growth, so it stops triggering title calls.

## Config

- Remove `title_update_interval_secs`: drop it from `ConfigData`, the docs
  (`docs/configuration/behavior.md`), `example_config/config.yaml` and the
  changeset. `harnx validate` should report it as an unknown key in old
  configs. Old configs must still load.
- The 1,000-token first-title threshold is a constant. Make it configurable
  only if a need shows up (builder's call: a constant is fine).
- `title_update_threshold` keeps its meaning and default.

## Approaches considered

- **Timer gated by minimum growth, or backoff when the title is unchanged.**
  This keeps the timer and only dampens it. Rejected: no other product uses
  time, and events capture when the topic can change.
- **Re-title after each tool round until the title comes back unchanged.**
  This adapts well but costs one extra call each time the title settles, and
  its state is harder to reason about. Rejected for this simpler set of
  triggers.
- **The agent sets its own title through a tool.** This needs no title calls,
  but it depends on the agent remembering to call the tool and costs schema
  tokens on every request. Not pursued.
- **Chosen:** event triggers plus the existing growth threshold (user's
  proposal).

## Consequences to accept

- Interactive sessions with many short turns get one title call per turn
  (trigger 2). This is bounded by how fast a person types, and it lets the title
  follow a change of subject.
- Titles no longer refresh while a tool loop runs, unless the context grows by
  the threshold.

## Left to the builder

- Where to measure "messages-only" tokens (for example
  `model.total_tokens(&session.messages)`) and where to hook the compaction
  trigger (around `apply_compaction_summary` in
  `crates/harnx-runtime/src/config/session_ops_compaction.rs`, including
  NATS-side compaction).
- Whether `title_last_updated_at` and `mid_loop_title_interval_elapsed` can be
  deleted outright (expected yes).
- Tests for each trigger and for the waiting-agent case: a tool round with
  little growth and an existing title must not claim titling.
