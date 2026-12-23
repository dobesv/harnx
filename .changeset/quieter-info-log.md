---
harnx: patch
---

With trace export off, the default `info` log of `harnx-serve`, the worker and the tool servers no longer has a line for every tracing span and span field (`tool_call`, `llm_request`, `agent_activation` and so on). Failed model requests and failed tool calls now get their own log lines. Set `HARNX_LOG_LEVEL=debug` to see the span lines again.
