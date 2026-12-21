//! Synthesized `bash` ToolDeclaration for script mode (#2537).
//!
//! When an agent's `bash_tools` resolves to a non-empty inner tool set, the
//! model gets one extra `bash` tool whose arguments mirror `bash_exec`, plus
//! `env` for passing text into the script without shell quoting. The
//! script crate generates its dialect guide from the backend and inner schemas.

use harnx_core::tool::{JsonSchema, ToolDeclaration};

/// The tool name agents see when `bash_tools` resolves to a non-empty set.
/// Distinct from `bash_exec`, which shells out to a real host shell.
pub const BASH_TOOL_NAME: &str = "bash";

const BASH_PROMPT_SERVER: &str = "builtin:bash-code-mode";

/// Recover the exact inner catalog captured when a model's synthetic Bash
/// declaration was selected. Its presence reserves dispatch even on a cold
/// resume whose live config has not discovered those helpers yet.
pub(crate) fn synthesized_bash_inner_tools(
    tools: &[ToolDeclaration],
) -> Option<Vec<ToolDeclaration>> {
    tools
        .iter()
        .find(|tool| tool.name == BASH_TOOL_NAME)
        .and_then(|tool| tool.prompt.as_ref())
        .filter(|prompt| prompt.server == BASH_PROMPT_SERVER)
        .map(|prompt| prompt.inner_tools.clone())
}

/// The call row shows the script, and only each env variable's name and size:
/// env carries long text such as a delegation prompt, which would otherwise
/// fill the transcript the way the YAML fallback prints every argument.
pub(crate) const BASH_CALL_TEMPLATE: &str = "```bash\n{{ args.script }}\n```{% if args.env %}\nenv: {% for var in args.env %}{{ var.name }} ({{ var.value | default('') | length }} chars){% if not loop.last %}, {% endif %}{% endfor %}{% endif %}{% if args.timeout_secs or args.head_lines is number or args.tail_lines is number or args.max_output_bytes is number %}\n{% if args.timeout_secs %}[{{ args.timeout_secs }}s] {% endif %}{% if args.head_lines is number %}[head:{{ args.head_lines }}] {% endif %}{% if args.tail_lines is number %}[tail_lines:{{ args.tail_lines }}] {% endif %}{% if args.max_output_bytes is number %}[:{{ args.max_output_bytes }}b] {% endif %}{% endif %}";

/// Build the `bash` declaration for a resolved inner tool set. The set must
/// already exclude control tools (see `tool_selection::select_bash_inner_tools`).
pub(crate) fn synthesize_bash_declaration(inner_tools: &[ToolDeclaration]) -> ToolDeclaration {
    ToolDeclaration {
        coalesce: None,
        prompt: Some(harnx_core::tool_prompt::ToolPrompt {
            server: BASH_PROMPT_SERVER.into(),
            template: "{{ server_tools[0].description }}".into(),
            model_description: Some("Run Bash or Python scripts using the available tool commands. See the Bash code mode instructions in the system prompt.".into()),
            inner_tools: inner_tools.to_vec(),
            ..Default::default()
        }),
        name: BASH_TOOL_NAME.to_string(),
        description: bash_tool_description(inner_tools),
        parameters: bash_parameters(),
        mcp_tool_name: None,
        mcp_server_name: None,
        call_template: Some(BASH_CALL_TEMPLATE.to_string()),
        result_template: None,
        // A script fans out into multiple side-effecting tool calls; on worker
        // loss it is reported interrupted and never rerun (plan note
        // "decisions", worker-loss section), so both hints must stay false.
        idempotent_hint: Some(false),
        read_only_hint: Some(false),
        // Execution-kind like the shell tool it replaces (`bash_exec`); used
        // by progress rendering and UI grouping.
        kind: Some(harnx_core::event::ToolKind::Execute),
    }
}

/// `bash` mirrors `bash_exec`'s arguments, plus `env` for text the script
/// should receive without shell quoting.
fn bash_parameters() -> JsonSchema {
    let schema = serde_json::json!({
        "type": "object",
        "properties": {
            "script": {
                "type": "string",
                "description": "Bash script to run, or a Python script when the first line is #!/usr/bin/env python3. The shell commands available to the script are the tool commands in the Bash code mode instructions."
            },
            "env": {
                "type": ["array", "null"],
                "description": "Variables set in the script's environment before it runs. Put long or quote-heavy text here (a prompt, file content, text to replace) and use it as \"$NAME\", always in double quotes, so it needs no shell escaping; Python reads it with os.getenv(\"NAME\"). Names are shell variable names; names the shell uses (PATH, IFS, HOME, BASH_*, BASHKIT_* and similar) are rejected.",
                "items": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "value": {"type": "string"}
                    },
                    "required": ["name", "value"],
                    "additionalProperties": false
                }
            },
            "timeout_secs": {
                "type": "integer",
                "default": harnx_script::ScriptLimits::default().timeout_secs,
                "description": "Kill the script after this many seconds. 0 means no deadline."
            },
            "head_lines": {
                "type": "integer",
                "description": "Return only the first N lines of the script output."
            },
            "tail_lines": {
                "type": "integer",
                "description": "Return only the last N lines of the script output (combined with head_lines shows both ends)."
            },
            "on_overflow": harnx_structure::overflow::schema(),
            "max_output_bytes": {
                "type": "integer",
                "description": "Truncate the script output to this many bytes. Per-line clipping is off by default; long lines are bounded by the byte cap and line window."
            }
        },
        "required": ["script"]
    });
    serde_json::from_value::<JsonSchema>(schema).expect("bash tool schema is valid")
}

/// Use the same schema conversion as BashToolProvider's executable catalog.
fn bash_tool_description(inner_tools: &[ToolDeclaration]) -> String {
    let specs: Vec<_> = inner_tools
        .iter()
        .map(|tool| harnx_script::commands::ToolSpec {
            name: tool.name.clone(),
            description: tool.description.clone(),
            schema: tool.parameters.as_value().clone(),
            output: None,
            output_schema: None,
        })
        .collect();
    harnx_script::description::bash_tool_description(
        &specs,
        crate::bash_inner::DEFAULT_MAX_CONCURRENT_INNER_CALLS,
        crate::bash_inner::DEFAULT_MAX_INNER_CALLS_PER_SCRIPT,
    )
}

#[cfg(test)]
mod tests {
    use super::{synthesize_bash_declaration, BASH_CALL_TEMPLATE};
    use harnx_core::tool::render_tool_call_template;
    use serde_json::{json, Value};

    fn render(args: Value) -> String {
        render_tool_call_template(BASH_CALL_TEMPLATE, &args, "raw").expect("bash call renders")
    }

    #[test]
    fn call_row_shows_the_script() {
        assert_eq!(
            render(json!({"script": "echo hi"})),
            "```bash\necho hi\n```"
        );
        assert_eq!(
            render(json!({"script": "x", "env": null, "timeout_secs": 30, "tail_lines": 5})),
            "```bash\nx\n```\n[30s] [tail_lines:5] "
        );
    }

    #[test]
    fn call_row_shows_env_names_and_sizes_not_values() {
        let prompt = "secret-ish prompt ".repeat(100);
        let rendered = render(json!({
            "script": "thalia_session_send --message \"$PROMPT\"",
            "env": [{"name": "PROMPT", "value": prompt}, {"name": "EMPTY", "value": ""}],
        }));
        assert_eq!(
            rendered,
            "```bash\nthalia_session_send --message \"$PROMPT\"\n```\nenv: PROMPT (1800 chars), EMPTY (0 chars)"
        );
    }

    #[test]
    fn declaration_carries_the_call_template_and_a_name_value_env() {
        let bash = synthesize_bash_declaration(&[]);
        assert_eq!(bash.call_template.as_deref(), Some(BASH_CALL_TEMPLATE));
        let env = &bash.parameters.as_value()["properties"]["env"];
        assert_eq!(env["type"], json!(["array", "null"]));
        assert_eq!(env["items"]["required"], json!(["name", "value"]));
        assert_eq!(env["items"]["additionalProperties"], false);
    }

    #[test]
    fn script_parameter_mentions_the_python_shebang() {
        let bash = synthesize_bash_declaration(&[]);
        let script = &bash.parameters.as_value()["properties"]["script"]["description"];
        assert!(
            script
                .as_str()
                .is_some_and(|text| text.contains("#!/usr/bin/env python3")),
            "script description: {script}"
        );
    }
}
