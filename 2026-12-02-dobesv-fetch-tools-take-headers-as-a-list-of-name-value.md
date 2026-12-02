# Fetch tools: take headers as a list of name/value pairs

## Goal
Implement #3101: change `headers` in `FetchParams` (`crates/harnx-fetch-tools/src/server/params.rs`) from a free-form string map to an array of `{name, value}` objects (`required` both, `additionalProperties: false`), so the six fetch tools pass OpenAI strict mode (`crates/harnx-client/src/openai_strict.rs`).

## Requirements
- Declared schema: array of `{name, value}` objects only.
- Input compatibility: accept legacy map form and `null` on deserialization (user middleware, stored sessions).
- Invalid header name/value or duplicate header name returns a recoverable tool error.
- Check shipped middleware/hooks writing `headers`; update in the same change.
- Script mode: repeated `--flag NAME=value` rule applies to `headers` once implemented.
- Update tests and documentation.

## Scope Expansion: Fold in #3100
- `bash_exec`/`bash_spawn` `env` (`crates/harnx-bash-tools/src/server/params.rs`): schema `["array", "null"]` of closed `{name, value}` objects; accept legacy map and `null` on input; repeated/invalid names return a recoverable error.
- Update shipped middleware (`packages/{pantheon,coding}/middleware/proxy-auth.py`) and example credential middleware (`example_config/credential-tools/middleware/{aws,k8s}-creds.py`) to handle list and dict `env` and emit list `env`.
- `harnx-script` flag rule (`crates/harnx-script/src/schema.rs`): array of closed `{name, value}` string objects maps to repeated `--flag NAME=value`, split at first `=`; missing `=` or empty name is a usage error (exit 2); help/synopsis uses `[--env <name=value>]...`; `--json` and Python `tools.NAME(...)` keep the list-of-objects shape. Applies to fetch `headers` automatically.

## Tasks
- `context-assembly` — done
- `synthesis` — done
- `deliver` — done

## Decisions and learnings

- **Shared name/value list helper (`harnx_toolset_server::name_value`)**: List/legacy-map/null parsing, value-free error messages, and the closed `{name, value}` item schema live in `crates/harnx-toolset-server/src/name_value.rs`. Positional `["name", "value"]` tuples are rejected, and each tool supplies a `NameValueCollector` with its own duplicate policy (case-insensitive for HTTP headers, exact for bash `env`).
- **Fetch schema and recoverable errors**: `FetchParams.headers` uses `Vec<(String, String)>` and `FetchClient::fetch` / `parse_headers` take `&[(String, String)]`. `FetchServer::call_tool` parses arguments inside `domain_result` so malformed or duplicate headers return recoverable tool errors rather than JSON-RPC errors. The fetch schema helper lives in `crates/harnx-fetch-tools/src/server/schema.rs`.
- **Whole-schema strictness tests**: Rather than adding tool-crate dev-dependencies to `harnx-client`, whole-schema strictness checks live in `crates/harnx-runtime/src/nats_worker/subagent_toolset/tool_server_strict_tests.rs`. They invoke each server's `--list-tools --format json` (with `--no-sandbox` for `harnx-bash-tools`) against `target/debug` binaries and assert `strict == true` for all six fetch tools and `bash_exec`/`bash_spawn`. Run `cargo build --workspace` after schema edits before running runtime/middleware tests.
- **Middleware and credential hardening**: Shipped `proxy-auth.py` and example `aws-creds.py` / `k8s-creds.py` accept omitted, null, legacy map, and list `env`, validate caller entries, and reject malformed or duplicate entries cleanly without echoing values or dispatching subprocesses.
- **Documentation and example test coupling**: `crates/harnx-runtime/tests/it/middleware/documentation.rs` requires `example_config/config.yaml` (`# BEGIN middleware example`..`# END middleware example`) to match the first example in `docs/middleware/configuration.md` and indexes `docs/middleware/*.md` fenced blocks by position.
- **Review outcome**: Approved after fixing recoverable argument handling, hardening list/middleware error paths, extracting shared `name_value` parsing, and updating provider/script/middleware documentation. Follow-up candidate (out of scope): migrate in-process `bash` tool `EnvVar` (`crates/harnx-runtime/src/bash_provider.rs`) to `harnx_toolset_server::name_value`.
