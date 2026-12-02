//! Model-facing script guide generated from the same catalog as command help.

use crate::{commands::ToolSpec, help::synopsis, FsLimits, ScriptLimits};

mod change_report;
mod examples;

const PURPOSE: &str = "Chain this agent's tool commands and process their results in one round trip. Worth it for loops, many calls, or filtering a large result down to what you need. For a single call, a tool that needs approval, or a result you want to read in full, call the tool directly if you have it.\n\n";

const DIALECT: &str = "Dialect: in-process Bash (BashKit), not host Bash. Only tool commands reach host services, through their normal permissions and hooks; there is no host filesystem, network or other program. Each run gets a fresh in-memory filesystem, cwd /tmp, discarded when the script exits; session media is read-only at /attachments/<media CID as given>. set -e is on, with the standard Bash exceptions and no pipefail unless you set it; use set +e to handle failures yourself (fatal errors still stop the script).\n\n";

/// Every command named here is checked against the backend's builtins.
const BUILTINS: &str = "Commands: the usual coreutils and text tools, including awk, sed, jq, yq, tomlq, rg, diff, patch, tar, zip, base64, sha256sum, bc and envsubst. Tool commands below win over a builtin of the same name.\n\n";

const PYTHON_BASE: &str = "Python: python3 (or python) is Monty, an embedded subset, not CPython: no inheritance, metaclasses or third-party imports; open() and pathlib use the run's filesystem. A script whose first line is #!/usr/bin/env python3 runs as Python.";

const PYTHON_TOOLS: &str = " Tools: tools.NAME(property=value, ...) (required ones may be positional); getattr(tools, \"odd-name\") for names Python can't spell. A call returns what NAME -o json prints: a dict (help NAME lists FIELDS; notes flags a cut-off result; a non-zero exit_code doesn't raise), else the command's text. A tool failure raises RuntimeError. Calls run one at a time within the command call limit.";

const PYTHON_END: &str = " No subprocesses or network requests.\n\n";

const ARGUMENTS_HEAD: &str = "Tool arguments/discovery:\n\
- Property names become --kebab-case flags; strings/numbers take plain values (optional ones too: --path src, not JSON), booleans use --flag / --no-flag, scalar arrays repeat flags, {name, value} lists repeat --flag NAME=value (split at the first =), objects and multi-type values take quoted JSON. No positional arguments.\n\
- --json '<object>' supplies original property keys; --json - reads stdin. Flags override base keys regardless of order. Stdin is otherwise ignored by tool commands.\n\
- Without a shell form, output defaults to structuredContent JSON when present, otherwise text, which can still carry decoration such as line numbers. -o json|text overrides rendering (not sent to the tool).\n\
- A tool with a shell form (help <tool> shows its OUTPUT) prints like a command: a file read like cat, a search like grep -n with exit 1 when nothing matches, a command (bash_exec) like bash -c with its own exit status, so under set -e use it in if or ||, or add || true. Notes about cut-off results go to stderr, so check the report before trusting a count. -o json prints the tool's fields; help <tool> lists them under FIELDS when the tool declares them.\n";

const ARGUMENTS_TAIL: &str = "\
- tools [quoted-glob] lists synopses; help <tool> [tool ...] or <tool> --help shows full schema-derived help without dispatch.\n\
- Tool exits: 0 success, 1 tool error, 2 usage error or a tool's own error status, 126 needs approval (call directly instead), blocked or rejected, 127 unknown command. Run timeout: 124; cancellation: 130. A command's own timeout is 124 and one that could not start 125.\n\
- An image from a tool command prints as an [attachment: ...] line; if that exact line reaches the script's stdout and the script exits 0, you are shown the image. Redirect or capture the line (> /dev/null, $(...), -o json) and the image is not shown.\n\n";

const QUOTING: &str = "Passing text:\n\
- Long or quote-heavy text (a prompt, file content): put it in the bash tool's env parameter and use \"$NAME\", double-quoted; Python reads os.getenv(\"NAME\").\n\
- Binary as base64 text: \"$(base64 -w0 /tmp/x.png)\".\n";

/// Describe the resolved inner catalog. Admission limits belong to the runtime,
/// so the caller supplies its configured concurrency and per-script call caps.
/// Shell/VFS/Python defaults come from the backend's own limit types.
pub fn bash_tool_description(
    tools: &[ToolSpec],
    max_concurrent_inner_calls: usize,
    max_inner_calls_per_script: usize,
) -> String {
    let mut tools: Vec<_> = tools.iter().collect();
    tools.sort_by(|a, b| a.name.cmp(&b.name));
    let mut text = format!(
        "{PURPOSE}{DIALECT}{BUILTINS}{}Tool commands:\n",
        python_paragraph(!tools.is_empty())
    );
    for tool in &tools {
        text.push_str("- ");
        text.push_str(&synopsis(&tool.name, &tool.schema, &tool.description));
        text.push('\n');
    }
    text.push('\n');
    text.push_str(ARGUMENTS_HEAD);
    text.push_str(&change_report::bullet(&tools));
    text.push_str(ARGUMENTS_TAIL);
    text.push_str(QUOTING);
    if let Some(idiom) = examples::attachment_idiom(&tools) {
        text.push_str(&format!(
            "- Create a PNG attachment from a file: `{idiom}`.\n"
        ));
    }
    text.push_str(&examples::pipeline(&tools));
    text.push_str(&limits(
        max_concurrent_inner_calls,
        max_inner_calls_per_script,
    ));
    text
}

/// The Python paragraph; the sentences about `tools` only when the script
/// has tool commands to call.
fn python_paragraph(has_tools: bool) -> String {
    let tools = if has_tools { PYTHON_TOOLS } else { "" };
    format!("{PYTHON_BASE}{tools}{PYTHON_END}")
}

fn limits(concurrent: usize, calls: usize) -> String {
    let script = ScriptLimits::default();
    let fs = FsLimits::default();
    format!(
        "\nLimits: {} shell commands; {} stdout and {} stderr captured (head_lines, tail_lines and max_output_bytes only trim the report). Files: {} each, {} total; /attachments reads up to {} per file and {} per run and can't be listed, so use CIDs you know. Inner tools: {concurrent} concurrent, {calls} admitted calls per script. Python: {} memory per invocation.\n",
        script.max_commands,
        bytes(script.max_stdout_bytes as u64),
        bytes(script.max_stderr_bytes as u64),
        bytes(fs.max_file_size),
        bytes(fs.max_total_bytes),
        bytes(fs.max_file_size),
        bytes(fs.max_total_bytes),
        bytes(script.max_python_memory_bytes as u64),
    )
}

fn bytes(bytes: u64) -> String {
    if bytes > 0 && bytes.is_multiple_of(1_000_000) {
        format!("{} MB", bytes / 1_000_000)
    } else if bytes > 0 && bytes.is_multiple_of(1_048_576) {
        format!("{} MiB", bytes / 1_048_576)
    } else {
        format!("{bytes} bytes")
    }
}

#[cfg(test)]
mod tests;
