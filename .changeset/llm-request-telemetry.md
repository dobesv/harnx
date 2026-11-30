---
harnx: minor
---
Trace spans now account for every model request, streaming or not, so a local OTLP backend such as OpenObserve can total usage and cost per session, agent, model and call purpose.

A new `llm_call` span covers each logical model call (a turn's reply, a title or a compaction summary), and each provider request inside it gets an `llm_request` span with its attempt number, the model actually used, its outcome, time to first output, the token usage the provider reported and the estimated cost. Streaming requests now record usage and cost too, and a request without reported usage, with only part of it, or with an incomplete price says so instead of showing zero or a full cost. When OTLP export is on, a frontend gives its local worker up to 3 seconds to flush spans when it exits, so one-shot `harnx prompt` runs no longer lose their traces. `harnx-mock-llm` scripts can report token usage per turn. See `docs/tracing.md` for the attributes and a direct-to-OpenObserve setup.
