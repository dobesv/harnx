---
pantheon: minor
---
Pantheon's general implementers are now a ladder of model strength and cost: Hermes, Arachne, Hephaestus and Plato.

Breaking: the `athena` and `hestia` agents are removed. Patches, sessions and `use_tools` entries that name them (`athena_session_*`, `hestia_session_*`) stop resolving; use `arachne` or `hephaestus` instead.

- `arachne` is new: it takes well-specified work that follows existing patterns, including test fixes and dependency updates, on Sonnet 5.5 first.
- `hephaestus` is the default implementer and now starts on Opus 5.5, then Sol 6.2 at high effort. Its prompt gains the role guidance the other implementers have: find the cause before fixing, finish a refactor at every call site, and say when the task as described would give a worse result.
- `hermes` takes over mechanical chores and Hestia's optional direct MiniMax fallback. Its Bedrock fallback is now Luna instead of MiniMax M2.5, which stops at 8K output tokens.
- Atlas and Sisyphus choose between the four by difficulty and send anything unclear to `hephaestus`.
- Seven agents no longer start on GLM 5.3: Metis, Urania and Nemesis start on Opus 5.5, Opis on Sol 6.2, and Mnemosyne and Tyche on Gemini 4 Hydrogen. Rhadamanthus stays on GLM 5.3 so the three Judges use three model families.
- Erato and Iris fall back to Kimi K3 on Bedrock, because GLM 5.3 can't read images.
- The compactors try Bedrock Luna before Gemini 3.5 Flash-Lite and Haiku 5.5.
- Apollo no longer lists `plans_list_tasks`, which no other implementer had.
