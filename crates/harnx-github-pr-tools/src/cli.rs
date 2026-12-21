// SPDX-License-Identifier: MIT OR Apache-2.0

//! The binary's own flags. The shared runner parses the transport flags again, so this
//! parser accepts them, reads `--session-cluster`, `--github-api-url`,
//! `--github-web-url` and `--webhook-addr`, and rejects anything else.

use crate::{
    config::ENV_WEBHOOK_ADDR,
    server::{ServerOptions, API_URL_ENV, WEB_URL_ENV},
    tools::SESSION_CLUSTER_ENV,
};

const NAME: &str = "harnx-github-pr-tools";
const RUNNER_VALUE_FLAGS: [&str; 6] = [
    "--metrics-addr",
    "--healthz-addr",
    "--host",
    "--port",
    "--name",
    "--format",
];

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Cli {
    pub help: bool,
    pub options: ServerOptions,
}

pub const HELP: &str = "\
harnx-github-pr-tools: the github_pr toolset (watch, read, artifact and write tools for
GitHub pull requests) and its pull request poller.

Server options:
  --session-cluster <CLUSTER>  Cluster through which updates reach cloud sessions
                               [env: HARNX_GITHUB_PR_SESSION_CLUSTER]
  --github-api-url <URL>       GitHub REST API base [env: HARNX_GITHUB_API_URL]
                               [default: https://api.github.com]
  --github-web-url <URL>       GitHub web origin for artifact attachments
                               [env: HARNX_GITHUB_WEB_URL] [default: https://github.com
                               when the API URL is https://api.github.com, else none]
  --webhook-addr <HOST:PORT>   Serve the GitHub webhook receiver (POST /github/webhook)
                               on this address; needs HARNX_GITHUB_PR_WEBHOOK_SECRET
                               [env: HARNX_GITHUB_PR_WEBHOOK_ADDR] [default: none, no receiver]

Shared toolset options:
  --mcp-stdio | --mcp-http [--host H] [--port P (default 3012)]
  --list-tools [--format text|json]
  --name <NAME>  --enable-tool <GLOB>  --metrics-addr <ADDR>  --healthz-addr <ADDR>
";

/// Split `--flag=value`, or take the next argument as the value.
fn value(
    flag: &str,
    inline: Option<&str>,
    args: &mut impl Iterator<Item = String>,
) -> anyhow::Result<String> {
    match inline {
        Some(value) => Ok(value.to_owned()),
        None => args
            .next()
            .ok_or_else(|| anyhow::anyhow!("{NAME}: {flag} requires a value")),
    }
}

/// Parse `args` (without the program name); `env` supplies the variables flags default to.
pub fn parse(args: &[String], env: &dyn Fn(&str) -> Option<String>) -> anyhow::Result<Cli> {
    let mut cli = Cli::default();
    let mut args = args.iter().cloned();
    while let Some(arg) = args.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => {
                (flag.to_owned(), Some(value.to_owned()))
            }
            _ => (arg.clone(), None),
        };
        match flag.as_str() {
            "--help" | "-h" => cli.help = true,
            "--mcp-stdio" | "--mcp-http" | "--list-tools" if inline.is_none() => {}
            "--session-cluster" => {
                cli.options.session_cluster = Some(value(&flag, inline.as_deref(), &mut args)?);
            }
            "--github-api-url" => {
                cli.options.api_url = Some(value(&flag, inline.as_deref(), &mut args)?)
            }
            "--github-web-url" => {
                cli.options.web_url = Some(value(&flag, inline.as_deref(), &mut args)?)
            }
            "--webhook-addr" => {
                cli.options.webhook_addr = Some(value(&flag, inline.as_deref(), &mut args)?)
            }
            "--enable-tool" => drop(value(&flag, inline.as_deref(), &mut args)?),
            flag if RUNNER_VALUE_FLAGS.contains(&flag) => {
                drop(value(flag, inline.as_deref(), &mut args)?)
            }
            _ => anyhow::bail!("{NAME}: unknown argument: {arg}"),
        }
    }
    let present = |value: Option<String>| value.filter(|v| !v.trim().is_empty());
    cli.options.session_cluster =
        present(cli.options.session_cluster).or_else(|| present(env(SESSION_CLUSTER_ENV)));
    cli.options.api_url = present(cli.options.api_url).or_else(|| present(env(API_URL_ENV)));
    cli.options.web_url = present(cli.options.web_url).or_else(|| present(env(WEB_URL_ENV)));
    cli.options.webhook_addr =
        present(cli.options.webhook_addr).or_else(|| present(env(ENV_WEBHOOK_ADDR)));
    Ok(cli)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str], env: &[(&str, &str)]) -> anyhow::Result<Cli> {
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let env: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| ((*k).into(), (*v).into()))
            .collect();
        parse(&args, &move |name| {
            env.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone())
        })
    }

    #[test]
    fn reads_own_flags_in_both_forms_and_env_fallbacks() {
        let cli = run(
            &[
                "--session-cluster",
                "east",
                "--github-api-url=http://ghproxy",
                "--github-web-url",
                "https://ghe.example",
            ],
            &[],
        )
        .unwrap();
        assert_eq!(cli.options.session_cluster.as_deref(), Some("east"));
        assert_eq!(cli.options.api_url.as_deref(), Some("http://ghproxy"));
        assert_eq!(cli.options.web_url.as_deref(), Some("https://ghe.example"));
        let cli = run(
            &[],
            &[
                (SESSION_CLUSTER_ENV, "west"),
                (API_URL_ENV, "http://x"),
                (WEB_URL_ENV, "https://w"),
            ],
        )
        .unwrap();
        assert_eq!(cli.options.session_cluster.as_deref(), Some("west"));
        assert_eq!(cli.options.api_url.as_deref(), Some("http://x"));
        assert_eq!(cli.options.web_url.as_deref(), Some("https://w"));
        let cli = run(
            &["--session-cluster=east"],
            &[(SESSION_CLUSTER_ENV, "west")],
        )
        .unwrap();
        assert_eq!(cli.options.session_cluster.as_deref(), Some("east"));
    }

    #[test]
    fn reads_the_webhook_address_in_both_forms_and_from_the_environment() {
        let addr =
            |args: &[&str], env: &[(&str, &str)]| run(args, env).unwrap().options.webhook_addr;
        assert_eq!(
            addr(&["--webhook-addr", "0.0.0.0:8090"], &[]).as_deref(),
            Some("0.0.0.0:8090")
        );
        assert_eq!(
            addr(
                &["--webhook-addr=127.0.0.1:9"],
                &[(ENV_WEBHOOK_ADDR, "0.0.0.0:1")]
            )
            .as_deref(),
            Some("127.0.0.1:9")
        );
        assert_eq!(
            addr(&[], &[(ENV_WEBHOOK_ADDR, "0.0.0.0:8090")]).as_deref(),
            Some("0.0.0.0:8090")
        );
        assert_eq!(addr(&[], &[(ENV_WEBHOOK_ADDR, " ")]), None);
        assert!(run(&["--webhook-addr"], &[]).is_err());
    }

    #[test]
    fn accepts_the_runner_flags() {
        let cli = run(
            &[
                "--mcp-http",
                "--host",
                "127.0.0.1",
                "--port=0",
                "--metrics-addr",
                ":9",
                "--healthz-addr=:8",
                "--name",
                "gh",
                "--enable-tool",
                "watch_*",
                "--enable-tool=list_*",
                "--list-tools",
                "--format=json",
            ],
            &[],
        )
        .unwrap();
        assert!(!cli.help);
        assert!(run(&["-h"], &[]).unwrap().help);
    }

    #[test]
    fn rejects_unknown_flags_and_missing_values() {
        assert!(run(&["--sesion-cluster", "x"], &[])
            .unwrap_err()
            .to_string()
            .contains("unknown argument"));
        assert!(run(&["--session-cluster"], &[])
            .unwrap_err()
            .to_string()
            .contains("requires a value"));
        assert!(run(&["--list-tools=yes"], &[]).is_err());
    }
}
