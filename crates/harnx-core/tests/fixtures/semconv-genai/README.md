# Vendored OpenTelemetry GenAI semconv JSON schemas

These files are copied unchanged from
[`open-telemetry/semantic-conventions-genai`](https://github.com/open-telemetry/semantic-conventions-genai),
directory `model/gen-ai/`, at commit
`d253b87292aa20a1a409071ebb802111f3f78856` (2026-12-02).

| File | Attribute |
| --- | --- |
| `gen-ai-input-messages.json` | `gen_ai.input.messages` |
| `gen-ai-output-messages.json` | `gen_ai.output.messages` |
| `gen-ai-system-instructions.json` | `gen_ai.system_instructions` |
| `gen-ai-tool-definitions.json` | `gen_ai.tool.definitions` |
| `gen-ai-tool-call-arguments.json` | `gen_ai.tool.call.arguments` |
| `gen-ai-tool-call-result.json` | `gen_ai.tool.call.result` |

`tests/it/trace_capture_shrink.rs` validates the output of
`harnx_core::trace_capture::shrink`, both untouched and shrunk, against them.

The tool-call argument and result schemas at this commit require a JSON
object. harnx records plain-text tool output as a JSON string, and an
oversized tool value it can't shrink becomes the string `"[omitted N bytes]"`,
so those two cases don't validate against them; the tests check object-shaped
tool values only.

To update, copy the same files from a newer commit, change the commit above and
rerun `cargo nextest run -p harnx-core`.
