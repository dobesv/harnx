//! The binary's own command-line parsing.

use harnx_toolset_server::output_policy::{OutputPolicies, OutputPolicyFlags};

/// What the binary itself reads from the command line; the runner parses the
/// shared transport flags again.
pub(crate) struct Cli {
    pub help: bool,
    pub output_policies: OutputPolicies,
}

pub(crate) fn parse_args() -> anyhow::Result<Cli> {
    parse_args_from(&std::env::args().collect::<Vec<_>>())
}

/// Prefix a shared output policy parse error with this binary's name.
fn prefixed(error: String) -> anyhow::Error {
    anyhow::anyhow!("harnx-exa-tools: {error}")
}

fn handle_enable_tool_arg(
    arg: &str,
    args: &mut impl Iterator<Item = String>,
) -> anyhow::Result<()> {
    if arg == "--enable-tool" {
        args.next()
            .ok_or_else(|| anyhow::anyhow!("--enable-tool requires a glob pattern argument"))?;
    }
    Ok(())
}

fn is_value_option(arg: &str) -> bool {
    [
        "--metrics-addr",
        "--healthz-addr",
        "--host",
        "--port",
        "--name",
        "--format",
    ]
    .iter()
    .any(|flag| arg == *flag || arg.strip_prefix(&format!("{flag}=")).is_some())
}

fn consume_value(arg: &str, args: &mut impl Iterator<Item = String>) {
    if !arg.contains('=') {
        args.next();
    }
}

fn parse_args_from(args: &[String]) -> anyhow::Result<Cli> {
    let mut help = false;
    let mut policy = OutputPolicyFlags::default();
    let mut args = args.iter().skip(1).cloned();
    while let Some(arg) = args.next() {
        if policy.set_switch(&arg) {
            continue;
        }
        let (flag, inline) = arg.split_once('=').unwrap_or((&arg, ""));
        if OutputPolicyFlags::VALUE_FLAGS.contains(&flag) {
            let value = if arg.contains('=') {
                inline.to_owned()
            } else {
                args.next()
                    .ok_or_else(|| anyhow::anyhow!("harnx-exa-tools: {flag} requires a value"))?
            };
            policy.assign(flag, &value).map_err(prefixed)?;
            continue;
        }
        match arg.as_str() {
            "--help" | "-h" => help = true,
            "--mcp-stdio" | "--mcp-http" | "--list-tools" => {}
            arg if is_value_option(arg) => consume_value(arg, &mut args),
            arg if arg == "--enable-tool" || arg.strip_prefix("--enable-tool=").is_some() => {
                handle_enable_tool_arg(arg, &mut args)?;
            }
            _ => anyhow::bail!("harnx-exa-tools: unknown argument: {arg}"),
        }
    }
    let output_policies = policy.build().map_err(prefixed)?;
    Ok(Cli {
        help,
        output_policies,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_cli(arguments: &[&str]) -> anyhow::Result<Cli> {
        let args = std::iter::once("harnx-exa-tools")
            .chain(arguments.iter().copied())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        parse_args_from(&args)
    }

    fn parse(arguments: &[&str]) -> anyhow::Result<bool> {
        parse_cli(arguments).map(|cli| cli.help)
    }

    #[test]
    fn policy_flags_apply_ordered_overrides_and_defaults() {
        use harnx_toolset_server::output_policy::ResultShape;
        let cli = parse_cli(&[
            "--max-result-bytes",
            "4096",
            "--result-shape=markdown",
            "--tool-result-policy=web_fetch_exa=max_bytes:8192,shape:json",
            "--tool-result-policy",
            "web_*=max_bytes:2048,retain:false",
            "--no-result-outline",
        ])
        .unwrap();
        let actual = ["other", "web_search_exa", "web_fetch_exa"].map(|tool| {
            let policy = cli.output_policies.for_tool(tool);
            (
                policy.max_bytes,
                policy.shape,
                policy.retain,
                policy.outline,
            )
        });
        assert_eq!(
            actual,
            [
                (4096, ResultShape::Markdown, true, false),
                (2048, ResultShape::Markdown, false, false),
                (8192, ResultShape::Json, true, false),
            ]
        );
        assert!(
            !parse_cli(&["--no-retain-result"])
                .unwrap()
                .output_policies
                .default_policy()
                .retain
        );
    }

    #[test]
    fn policy_options_require_valid_values() {
        for arguments in [
            vec!["--max-result-bytes=0"],
            vec!["--result-shape", "invalid"],
            vec!["--tool-result-policy=bad"],
            vec!["--max-result-bytes"],
        ] {
            let error = parse_cli(&arguments)
                .err()
                .expect("invalid policy rejected");
            assert!(error.to_string().starts_with("harnx-exa-tools:"), "{error}");
        }
    }

    #[test]
    fn accepts_transport_and_listener_flags() {
        assert!(!parse(&[
            "--mcp-http",
            "--host",
            "127.0.0.1",
            "--port=0",
            "--metrics-addr",
            ":8456",
            "--healthz-addr=:8457",
        ])
        .unwrap());
    }

    #[test]
    fn accepts_help_and_enable_tool_forms() {
        assert!(parse(&["--help"]).unwrap());
        assert!(parse(&["-h"]).unwrap());
        assert!(!parse(&["--enable-tool", "web_*", "--enable-tool=web_search_exa"]).unwrap());
    }

    #[test]
    fn rejects_unknown_and_missing_values() {
        assert!(parse(&["--unknown"])
            .unwrap_err()
            .to_string()
            .contains("unknown"));
        assert!(parse(&["--enable-tool"])
            .unwrap_err()
            .to_string()
            .contains("requires"));
    }

    #[test]
    fn accepts_name_override_forms() {
        assert!(!parse(&["--name", "review"]).unwrap());
        assert!(!parse(&["--name=review"]).unwrap());
    }

    #[test]
    fn accepts_list_tools_flags() {
        assert!(!parse(&["--list-tools"]).unwrap());
        assert!(!parse(&["--list-tools", "--format", "json"]).unwrap());
        assert!(!parse(&["--list-tools", "--format=json"]).unwrap());
    }

    #[test]
    fn rejects_format_typo() {
        assert!(parse(&["--list-tools", "--formatt", "json"]).is_err());
        assert!(parse(&["--list-tools", "--formatt=json"]).is_err());
    }
}
