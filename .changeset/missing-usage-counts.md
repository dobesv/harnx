---
harnx: patch
---

Traces no longer show a token count as zero when an OpenAI-compatible or Gemini provider didn't report it. A request missing its input or output count now gets cost status `partial` instead of `priced`, and one with no usage at all gets `no_usage`.
