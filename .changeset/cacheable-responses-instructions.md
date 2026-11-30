---
harnx: patch
---
Make reusable GPT-6.2 Responses instructions eligible for prompt caching by placing them first in developer input on first-party OpenAI and Codex endpoints. Preserve legacy and custom endpoint behavior, and add a `responses_instructions` compatibility override. Codex retains only a small required top-level fallback instead of duplicating the full prompt.
