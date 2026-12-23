//! Call templates the client renders for each bash tool.
//!
//! `BashToolset::tools` must attach these, because `ToolSpec.meta` is the only
//! place any client reads a template from. Even `--mcp-stdio` goes through
//! `harnx_toolset_server`'s adapter, which rebuilds `list_tools` from
//! `ToolSpec`; nothing serves `BashServer`'s own `ServerHandler` outside tests.
//! The templates used to live only in that handler, so every bash tool call
//! rendered as a raw YAML dump of its arguments. Both sides read these consts
//! now so a parity test can catch either one drifting.
//!
//! ## Template rules
//!
//! - **Include the tool name** (`render_tool_call_template` only exposes
//!   `{ "args": args }` in the context; the name must be baked into the
//!   template as literal text).
//! - **Both TUI and CLI suppress the fallback header** when a rendered
//!   call_template body exists (TUI: `render.rs:111-116`; CLI:
//!   `cli_event_sink.rs:292-295`). A name-only template makes the tool name
//!   invisible.
//! - **Use the shared generator** for command templates: both the NATS
//!   registration site (`toolset.rs`) and MCP handler (`server/handler.rs`)
//!   call `command_template_call(name)`. The parity test
//!   `bash_toolset_call_templates_match_mcp_handler` enforces this; any
//!   future registration path must reuse the same helper.
//! - **Show a script with its shebang and no `$ ` prompt**: the TUI drops the
//!   fence line, so the shebang is all that tells the reader a command is
//!   Python rather than shell. `SPAWN_CALL` labels a script `[background]`
//!   because a trailing `&` would read as part of its code.

pub(crate) const EXEC_CALL: &str = "```{{ args.command | shebang_lang }}\n{% if args.command is startingwith(\"#!\") %}{{ args.command }}{% else %}$ {{ args.command }}{% endif %}\n```{% if args.working_dir or args.timeout_secs or args.head_lines is number or args.tail_lines is number or args.max_output_bytes is number %}\n{% if args.working_dir %}({{ args.working_dir }}) {% endif %}{% if args.timeout_secs %}[{{ args.timeout_secs }}s] {% endif %}{% if args.head_lines is number %}[head:{{ args.head_lines }}] {% endif %}{% if args.tail_lines is number %}[tail_lines:{{ args.tail_lines }}] {% endif %}{% if args.max_output_bytes is number %}[:{{ args.max_output_bytes }}b] {% endif %}{% endif %}";

pub(crate) const READ_EXEC_LOG_CALL: &str = "log {{ args.execution_id }}/{{ args.stream }}{% if args.grep %} /{{ args.grep }}/{% endif %}{% if args.offset %} +{{ args.offset }}{% endif %}{% if args.limit %} [:{{ args.limit }}]{% endif %}{% if args.tail %} [tail:{{ args.tail }}]{% endif %}{% if args.head_lines is number %} [head:{{ args.head_lines }}]{% endif %}{% if args.tail_lines is number %} [tail_lines:{{ args.tail_lines }}]{% endif %}{% if args.max_output_bytes is number %} [:{{ args.max_output_bytes }}b]{% endif %}";

pub(crate) const SPAWN_CALL: &str = "```{{ args.command | shebang_lang }}\n{% if args.command is startingwith(\"#!\") %}{{ args.command }}{% else %}$ {{ args.command }} &{% endif %}\n```{% if args.command is startingwith(\"#!\") %}\n[background]{% endif %}{% if args.working_dir %}\n({{ args.working_dir }}) {% endif %}{% if args.timeout_secs %}\n[{{ args.timeout_secs }}s kill] {% endif %}{% if args.wait is mapping %}\nwait [{% if args.wait.forever is defined and args.wait.forever %}forever{% elif args.wait.seconds is defined and args.wait.seconds is not none %}{{ args.wait.seconds }}s{% else %}240s{% endif %}]{% if args.wait.grep is defined and args.wait.grep is not none %} /{{ args.wait.grep }}/{% endif %}{% if args.wait.head_lines is defined and args.wait.head_lines is not none %} [head:{{ args.wait.head_lines }}]{% endif %}{% if args.wait.tail_lines is defined and args.wait.tail_lines is not none %} [tail:{{ args.wait.tail_lines }}]{% endif %}{% if args.wait.max_output_bytes is defined and args.wait.max_output_bytes is not none %} [:{{ args.wait.max_output_bytes }}b]{% endif %}{% endif %}";

pub(crate) const STATUS_CALL: &str = "status {{ args.execution_id }}{% if args.grep %} /{{ args.grep }}/{% endif %}{% if args.head_lines %} [head:{{ args.head_lines }}]{% endif %}{% if args.tail_lines %} [tail:{{ args.tail_lines }}]{% endif %}{% if args.max_output_bytes %} [:{{ args.max_output_bytes }}b]{% endif %}";

pub(crate) const WAIT_CALL: &str = "wait {{ args.execution_id }} [{% if args.forever %}forever{% elif args.seconds %}{{ args.seconds }}s{% else %}240s{% endif %}]{% if args.grep %} /{{ args.grep }}/{% endif %}{% if args.head_lines %} [head:{{ args.head_lines }}]{% endif %}{% if args.tail_lines %} [tail:{{ args.tail_lines }}]{% endif %}{% if args.max_output_bytes %} [:{{ args.max_output_bytes }}b]{% endif %}";

pub(crate) const TERMINATE_CALL: &str =
    "kill {{ args.execution_id }}{% if args.signal %} ({{ args.signal }}){% endif %}";

pub(crate) const ROLLBACK_FILE_CALL: &str = "rollback {{ args.commit_id | truncate(8, end='') }}{% if args.repo_path %} @ {{ args.repo_path }}{% endif %}";

pub(crate) const COMMAND_TEMPLATE_CALL_BODY: &str = "{% if args is mapping %}{% for key, value in args | dictsort %} {{ key }}={{ value | string | replace(\"\\r\", \" \") | replace(\"\\n\", \" \") | truncate(80) }}{% endfor %}{% endif %}";

/// Build a call template for a YAML-defined command tool.
///
/// Tool names match `^[a-zA-Z][a-zA-Z0-9_]*$`, so embedding them is safe. The
/// client renderer exposes only `args`, which requires baking the name into the template.
pub(crate) fn command_template_call(name: &str) -> String {
    let mut template = String::with_capacity(name.len() + COMMAND_TEMPLATE_CALL_BODY.len());
    template.push_str(name);
    template.push_str(COMMAND_TEMPLATE_CALL_BODY);
    template
}

#[cfg(test)]
mod tests {
    use super::{
        command_template_call, EXEC_CALL, READ_EXEC_LOG_CALL, SPAWN_CALL, STATUS_CALL, WAIT_CALL,
    };
    use harnx_core::tool::render_tool_call_template;
    use serde_json::{json, Value};

    fn render(args: &Value) -> String {
        render_tool_call_template(&command_template_call("gh_issue_view"), args, "")
            .expect("command call template should render")
    }

    fn render_exec(args: Value) -> String {
        render_tool_call_template(EXEC_CALL, &args, "").expect("exec call template should render")
    }

    fn render_spawn(args: Value) -> String {
        render_tool_call_template(SPAWN_CALL, &args, "").expect("spawn call template should render")
    }

    #[test]
    fn spawn_call_preserves_rendering_without_wait() {
        assert_eq!(
            render_spawn(json!({"command": "echo ready"})),
            "```sh\n$ echo ready &\n```"
        );
        assert_eq!(
            render_spawn(json!({"command": "echo ready", "working_dir": "/tmp"})),
            "```sh\n$ echo ready &\n```\n(/tmp) "
        );
        assert_eq!(
            render_spawn(json!({"command": "echo ready", "wait": null})),
            "```sh\n$ echo ready &\n```"
        );
        assert_eq!(
            render_spawn(json!({"command": "#!/usr/bin/env python3\nprint(42)"})),
            "```python\n#!/usr/bin/env python3\nprint(42)\n```\n[background]"
        );
    }

    #[test]
    fn exec_call_shows_scripts_with_their_shebang_and_no_shell_prompt() {
        assert_eq!(
            render_exec(json!({"command": "#!/usr/bin/env python3\nprint(42)"})),
            "```python\n#!/usr/bin/env python3\nprint(42)\n```"
        );
        // An interpreter without a fence label must not pass for shell either.
        assert_eq!(
            render_exec(json!({"command": "#!/usr/bin/env Rscript\nprint(42)"})),
            "```sh\n#!/usr/bin/env Rscript\nprint(42)\n```"
        );
    }

    #[test]
    fn exec_call_labels_only_supplied_limits() {
        assert_eq!(
            render_exec(json!({"command": "make test", "timeout_secs": 30})),
            "```sh\n$ make test\n```\n[30s] "
        );
        assert_eq!(
            render_exec(json!({"command": "ls", "working_dir": "/repo", "head_lines": null})),
            "```sh\n$ ls\n```\n(/repo) "
        );
        assert_eq!(
            render_exec(json!({"command": "ls", "head_lines": 0, "tail_lines": 5,
                "max_output_bytes": 1024})),
            "```sh\n$ ls\n```\n[head:0] [tail_lines:5] [:1024b] "
        );
    }

    #[test]
    fn read_exec_log_call_labels_only_supplied_limits() {
        let render =
            |args: Value| render_tool_call_template(READ_EXEC_LOG_CALL, &args, "").unwrap();
        assert_eq!(
            render(json!({"execution_id": "abc", "stream": "stdout"})),
            "log abc/stdout"
        );
        assert_eq!(
            render(
                json!({"execution_id": "abc", "stream": "stdout", "head_lines": 2,
                "tail_lines": 3, "max_output_bytes": 1024})
            ),
            "log abc/stdout [head:2] [tail_lines:3] [:1024b]"
        );
    }

    #[test]
    fn spawn_call_renders_default_nested_wait() {
        for wait in [
            json!({}),
            json!({"seconds": null, "forever": null, "head_lines": null, "tail_lines": null,
                "max_output_bytes": null, "grep": null}),
        ] {
            assert_eq!(
                crate::server::WaitOptions::default().limit().unwrap(),
                crate::server::WaitLimit::Seconds(240)
            );
            assert_eq!(
                render_spawn(json!({"command": "echo ready", "wait": wait})),
                "```sh\n$ echo ready &\n```\nwait [240s]"
            );
        }
        assert_eq!(
            render_spawn(json!({"command": "echo ready", "wait": {"grep": "error"}})),
            "```sh\n$ echo ready &\n```\nwait [240s] /error/"
        );
    }

    #[test]
    fn spawn_call_renders_forever_and_kill_deadline() {
        assert_eq!(
            render_spawn(json!({"command": "echo ready", "timeout_secs": 30,
                "wait": {"forever": true}})),
            "```sh\n$ echo ready &\n```\n[30s kill] \nwait [forever]"
        );
    }

    #[test]
    fn spawn_call_renders_all_nested_wait_options() {
        assert_eq!(
            render_spawn(json!({"command": "echo ready", "working_dir": "/tmp", "wait": {
                "seconds": 200, "head_lines": 2, "tail_lines": 3,
                "max_output_bytes": 1024, "grep": "error|warn"
            }})),
            "```sh\n$ echo ready &\n```\n(/tmp) \nwait [200s] /error|warn/ [head:2] [tail:3] [:1024b]"
        );
    }

    #[test]
    fn wait_and_status_calls_render_limits() {
        let wait = |args: Value| render_tool_call_template(WAIT_CALL, &args, "").unwrap();
        assert_eq!(wait(json!({"execution_id": "e1"})), "wait e1 [240s]");
        assert_eq!(
            wait(json!({"execution_id": "e1", "forever": true})),
            "wait e1 [forever]"
        );
        assert_eq!(
            wait(json!({"execution_id": "e1", "seconds": 30, "grep": "x"})),
            "wait e1 [30s] /x/"
        );
        assert_eq!(
            render_tool_call_template(STATUS_CALL, &json!({"execution_id": "e1"}), "").unwrap(),
            "status e1"
        );
    }

    #[test]
    fn command_template_call_renders_compact_arguments() {
        let rendered = render(&json!({
            "number": 1630,
            "repo": "dobesv/harnx"
        }));
        assert_eq!(rendered, "gh_issue_view number=1630 repo=dobesv/harnx");

        assert_eq!(render(&json!({})), "gh_issue_view");
        assert_eq!(render(&Value::Null), "gh_issue_view");

        // Non-string scalars coerce through `| string`; keys stay dictsorted.
        // MiniJinja renders booleans Jinja-style (`True`/`False`, capitalized).
        assert_eq!(
            render(&json!({"draft": true, "ratio": 1.5})),
            "gh_issue_view draft=True ratio=1.5"
        );

        let rendered = render(&json!({"body": "first\r\nsecond"}));
        assert_eq!(rendered, "gh_issue_view body=first  second");
        assert!(!rendered.contains(['\r', '\n']));

        let rendered = render(&json!({"body": "x".repeat(100)}));
        assert!(rendered.ends_with("..."), "missing ellipsis: {rendered:?}");
        assert_eq!(rendered.chars().count(), "gh_issue_view body=".len() + 80);
    }
}
