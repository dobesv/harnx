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
    anyhow::anyhow!("harnx-fetch-tools: {error}")
}

/// Parse `arg` as an output policy flag taking a value, in either the
/// `--flag VALUE` or `--flag=VALUE` form. False for any other argument.
fn assign_policy_value(
    flags: &mut OutputPolicyFlags,
    arg: &str,
    args: &mut impl Iterator<Item = String>,
) -> anyhow::Result<bool> {
    let (flag, inline) = match arg.split_once('=') {
        Some((flag, value)) => (flag, Some(value.to_owned())),
        None => (arg, None),
    };
    if !OutputPolicyFlags::VALUE_FLAGS.contains(&flag) {
        return Ok(false);
    }
    let value = match inline {
        Some(value) => value,
        None => args
            .next()
            .ok_or_else(|| anyhow::anyhow!("harnx-fetch-tools: {flag} requires a value"))?,
    };
    flags.assign(flag, &value).map_err(prefixed)?;
    Ok(true)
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
        if policy.set_switch(&arg) || assign_policy_value(&mut policy, &arg, &mut args)? {
            continue;
        }
        match arg.as_str() {
            "--help" | "-h" => help = true,
            "--mcp-stdio" | "--mcp-http" | "--allow-private-ip" | "--list-tools" => {}
            arg if is_value_option(arg) => consume_value(arg, &mut args),
            arg if arg == "--enable-tool" || arg.strip_prefix("--enable-tool=").is_some() => {
                handle_enable_tool_arg(arg, &mut args)?;
            }
            _ => anyhow::bail!("harnx-fetch-tools: unknown argument: {arg}"),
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
        let args = std::iter::once("harnx-fetch-tools")
            .chain(arguments.iter().copied())
            .map(str::to_owned)
            .collect::<Vec<_>>();
        parse_args_from(&args)
    }

    fn parse(arguments: &[&str]) -> anyhow::Result<bool> {
        parse_cli(arguments).map(|cli| cli.help)
    }

    #[test]
    fn accepts_output_policy_flags_in_both_forms() {
        use harnx_toolset_server::output_policy::ResultShape;
        let cli = parse_cli(&[
            "--max-result-bytes=4096",
            "--result-shape",
            "markdown",
            "--tool-result-policy",
            "fetch_json=shape:json,max_bytes:8192",
            "--tool-result-policy=fetch_html=retain:false",
            "--no-result-outline",
        ])
        .unwrap();
        let default = cli.output_policies.for_tool("fetch_txt");
        assert_eq!(default.max_bytes, 4096);
        assert_eq!(default.shape, ResultShape::Markdown);
        assert!(default.retain && !default.outline);
        let json = cli.output_policies.for_tool("fetch_json");
        assert_eq!((json.max_bytes, json.shape), (8192, ResultShape::Json));
        assert!(!cli.output_policies.for_tool("fetch_html").retain);
        let cli = parse_cli(&["--no-retain-result"]).unwrap();
        assert!(!cli.output_policies.for_tool("fetch_txt").retain);
    }

    #[test]
    fn rejects_bad_output_policy_values_with_the_binary_prefix() {
        for args in [
            &["--max-result-bytes", "12"][..],
            &["--result-shape=yaml-ish"],
            &["--tool-result-policy", "no-equals-sign"],
        ] {
            let error = parse(args).unwrap_err().to_string();
            assert!(
                error.starts_with("harnx-fetch-tools: invalid --"),
                "{error}"
            );
        }
        let error = parse(&["--max-result-bytes"]).unwrap_err().to_string();
        assert!(error.contains("requires a value"), "{error}");
    }

    #[test]
    fn accepts_transport_listener_and_security_flags() {
        assert!(!parse(&[
            "--allow-private-ip",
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
        assert!(!parse(&["--enable-tool", "fetch_*", "--enable-tool=fetch_html"]).unwrap());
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
