# Sub-agent session tools: take metadata.variables as a list

Issue: dobesv/harnx#3102

## Goal
Resolve dobesv/harnx#3102: in sub-agent session tools (`session_new`/`session_prompt`/`session_send`) declare `metadata.variables` as an array of `{name, value}` objects (same shape as `metadata.properties.set`) instead of a free-form string map, so `strict_parameters` (`crates/harnx-client/src/openai_strict.rs`) can send the tools strict.

## Semantics
- Omitted keeps stored variables; supplied list replaces wholesale; empty list clears.
- Duplicate names produce a recoverable error with no dispatch (like other invalid metadata updates).
- Still accept legacy map form on input (not in declared schema) for replays/middleware.
- `session_load` output (map of previews) is unchanged.
- Verify after change that `strict_parameters` accepts the full tool schema.
- Update docs and system-prompt text describing `metadata.variables`.

## Tasks
None.

## Decisions and learnings

### Implementation (`hephaestus`)
- A custom `deserialize_with = "deserialize_variables"` on `ChildSessionMetadataPatch.variables` (`crates/harnx-runtime/src/nats_session_metadata/child_patch.rs`) accepts a `{name, value}` list or the legacy map, treats `null` as omitted, and rejects duplicate names with a serde error (`"duplicate variable name \`X\` in metadata.variables"`). `parse_args` turns that into `ToolInvokeError::Recoverable` before any reservation.
- The strict schema check goes through the existing `responses_request_body` helper in `crates/harnx-runtime/src/nats_worker/subagent_toolset/policy_tests.rs` (new test `write_tool_schemas_are_sent_strict_with_metadata`), leaving `harnx-client`'s `strict_parameters` visibility (`pub(crate)`) unchanged.
- Sandbox note: the vendored `protoc` cannot execute in this sandbox, so `cargo build` needs `PROTOC=/usr/bin/protoc`.
- `rustqual` flags serde-only callees as untested, so a direct unit test of the deserializer is included.

### Repository knowledge (`pytheas`)
- Schema declaration (`crates/harnx-runtime/src/nats_worker/subagent_toolset/child_metadata/schema.rs`): `metadata_object_schema()` is shared by `session_new_spec`, `session_prompt_spec`, and `session_send_spec`. `properties_schema()` already used an array of `{name, value, ...}` objects for `properties.set`. `session_load_spec` takes `include_variables: boolean` and outputs preview maps (`child_metadata::variable_preview::insert_variables`), which stays unchanged.
- Boundary parsing and apply paths: `NewSessionArgs`, `PromptArgs`, and `SendArgs` deserialize `metadata: Option<ChildSessionMetadataPatch>` via `parse_args`. Folding both list and legacy map into `AgentVariables` (`BTreeMap<String, String>`) keeps stored-record equality (`already_holds`) working identically for both input forms. Unlike `properties.set` (where later entries overwrite earlier ones), `metadata.variables` rejects duplicate names.
- `strict_parameters` (`crates/harnx-client/src/openai_strict.rs`) refuses objects with `additionalProperties` other than absent/`false`, objects without `properties` unless `additionalProperties: false`, or depth > 10. Replacing `variables_schema()` with `{type: "array", items: {type: "object", properties: {name: {type: "string"}, value: {type: "string"}}, required: ["name", "value"], additionalProperties: false}}` removes the only open map in `session_new`, `session_prompt`, and `session_send`, keeping max object depth at 4.
- Related issues: `#3100` (`bash_exec`/`bash_spawn` `env`), `#3101` (fetch `headers`), `#3103` (PR `#3125`, `ScriptEnv` `{name, value}` list), `#3092` (shrinking per-agent session tool definitions).

### Knowledge maintenance (`mnemosyne`)
- Updated `docs/development/providers.md#tool-parameter-schemas` with the strict-mode `{name, value}` list pattern established in `#3102`:
  - Declare key/value parameters as an array of closed `{name, value}` string objects (`required: ["name", "value"]`, `additionalProperties: false`) so `openai_strict::strict_parameters` keeps the tool strict.
  - When migrating an existing map parameter, accept the undeclared `{name: value}` map form and `null` in a custom deserializer for replay/middleware compatibility, and reject duplicate names in both list and map inputs as a recoverable error before dispatch (`deserialize_variables` in `child_patch.rs`, `variables_schema` in `schema.rs`).
  - Keep `strict_parameters` `pub(crate)` in `harnx-client`; verify strict conversion from other crates via `OpenAIClient::from_config_for_test` (`endpoint: responses`) against a loopback listener and assert `tools[0]["strict"] == true` and converted `parameters`.
- Verified `docs/agents/delegation.md`, `instructions.jinja`, and `docs/development/providers.md` (`bash_exec`'s `env` and fetch `headers` remain free-form maps pending `#3100` and `#3101`) have no stale text.
