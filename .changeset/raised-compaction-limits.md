---
pantheon: patch
coding: patch
---
Raise the shipped `max_compactions_without_input` limits so they only stop turns that have clearly gone wrong. The old values (10 and 5) were close to what healthy turns reach: productive implementer turns in saved sessions hit 5–6 compactions without new input, and orchestrators run for many hours without any. Looping sessions reached 22–28. The limits are now 50 for `atlas`, `sisyphus` and `daedalus`, 30 for `iris`, `hephaestus`, `plato` and `coder`, and 20 for every other agent.
