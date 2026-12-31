// SPDX-License-Identifier: MIT OR Apache-2.0

//! Command-line flags and the settings made from them.

use anyhow::{bail, Context, Result};
use clap::builder::RangedU64ValueParser;
use harnx_healthz::HealthzFlags;
use harnx_metrics::MetricsFlags;
use harnx_runtime::config::LOCAL_CLUSTER_KEY;
use std::{fmt, path::PathBuf};
use tokio::sync::Semaphore;
use url::Url;

/// Chat with harnx agents in Slack.
///
/// The Slack tokens come from files or from the environment. No flag takes a token itself,
/// because other processes can see command lines.
#[derive(Debug, clap::Parser)]
#[command(name = "harnx-slack-gateway", version)]
pub struct Cli {
    /// File with the bot token (`xoxb-...`). HARNX_SLACK_BOT_TOKEN can hold the token instead.
    #[arg(long, env = "HARNX_SLACK_BOT_TOKEN_FILE", value_name = "PATH")]
    pub bot_token_file: Option<PathBuf>,

    /// File with the app-level token (`xapp-...`). HARNX_SLACK_APP_TOKEN can hold the token
    /// instead.
    #[arg(long, env = "HARNX_SLACK_APP_TOKEN_FILE", value_name = "PATH")]
    pub app_token_file: Option<PathBuf>,

    /// Cluster whose workers run the agents, from `nats_servers/<CLUSTER>.yaml`. The default is
    /// the local cluster, with a worker this process starts.
    #[arg(long, env = "HARNX_SLACK_CLUSTER", default_value = LOCAL_CLUSTER_KEY)]
    pub cluster: String,

    /// Agent that answers when a message names no other.
    #[arg(long, env = "HARNX_SLACK_DEFAULT_AGENT", value_name = "AGENT")]
    pub default_agent: String,

    /// Address of the harnx web UI, for links to sessions.
    #[arg(long, env = "HARNX_SLACK_WEB_URL", value_name = "URL")]
    pub web_url: Option<String>,

    /// Access rules file (default: access.yaml in the harnx config directory).
    #[arg(long, env = "HARNX_ACCESS_RULES", value_name = "PATH")]
    pub access_rules: Option<PathBuf>,

    /// Start without access rules, so that everyone in the Slack workspace can use every agent.
    /// Has no effect when there are access rules.
    #[arg(long, env = "HARNX_SLACK_ALLOW_EVERYONE")]
    pub allow_everyone: bool,

    /// Most Slack threads this process keeps up to date at the same time.
    #[arg(
        long,
        env = "HARNX_SLACK_MAX_THREADS",
        value_name = "COUNT",
        default_value_t = 50,
        value_parser = RangedU64ValueParser::<usize>::new().range(1..=Semaphore::MAX_PERMITS as u64)
    )]
    pub max_threads: usize,

    /// Connections to Slack, 1 to 10. Slack allows an app 10 in all, shared by every replica.
    #[arg(
        long,
        env = "HARNX_SLACK_CONNECTIONS",
        value_name = "COUNT",
        default_value_t = 2,
        value_parser = RangedU64ValueParser::<usize>::new().range(1..=10)
    )]
    pub connections: usize,

    /// Slack API address, for tests.
    #[arg(long, value_name = "URL", hide = true)]
    pub slack_api_url: Option<Url>,

    #[command(flatten)]
    pub metrics: MetricsFlags,

    #[command(flatten)]
    pub healthz: HealthzFlags,
}

/// What the gateway needs to know, checked and with the tokens read.
pub struct Settings {
    pub bot_token: String,
    pub app_token: String,
    pub cluster: String,
    pub default_agent: String,
    /// Without a slash at the end.
    pub web_url: Option<String>,
    /// The access rules file, when it isn't access.yaml in the config directory.
    pub access_rules: Option<PathBuf>,
    /// Start even when there are no access rules.
    pub open_access: bool,
    pub max_threads: usize,
    pub connections: usize,
    pub slack_api_url: Option<Url>,
}

impl Settings {
    pub fn from_cli(cli: &Cli) -> Result<Self> {
        Ok(Self {
            bot_token: BOT_TOKEN.read(cli.bot_token_file.as_ref())?,
            app_token: APP_TOKEN.read(cli.app_token_file.as_ref())?,
            cluster: cli.cluster.clone(),
            default_agent: cli.default_agent.clone(),
            web_url: cli.web_url.as_deref().map(check_web_url).transpose()?,
            access_rules: cli.access_rules.clone(),
            open_access: cli.allow_everyone,
            max_threads: cli.max_threads,
            connections: cli.connections,
            slack_api_url: cli.slack_api_url.clone(),
        })
    }
}

impl fmt::Debug for Settings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Settings")
            .field("bot_token", &"[hidden]")
            .field("app_token", &"[hidden]")
            .field("cluster", &self.cluster)
            .field("default_agent", &self.default_agent)
            .field("web_url", &self.web_url)
            .field("access_rules", &self.access_rules)
            .field("open_access", &self.open_access)
            .field("max_threads", &self.max_threads)
            .field("connections", &self.connections)
            .field("slack_api_url", &self.slack_api_url)
            .finish()
    }
}

/// The two places a token can come from.
pub(crate) struct TokenSource {
    pub flag: &'static str,
    pub variable: &'static str,
}

pub(crate) const BOT_TOKEN: TokenSource = TokenSource {
    flag: "--bot-token-file",
    variable: "HARNX_SLACK_BOT_TOKEN",
};
const APP_TOKEN: TokenSource = TokenSource {
    flag: "--app-token-file",
    variable: "HARNX_SLACK_APP_TOKEN",
};

impl TokenSource {
    fn read(&self, file: Option<&PathBuf>) -> Result<String> {
        let Self { flag, variable } = self;
        // An empty variable next to a file is how a deployment leaves the variable out.
        let value = std::env::var_os(variable).filter(|value| file.is_none() || !value.is_empty());
        let (token, source) = match (file, value) {
            (Some(_), Some(_)) => bail!("give the token with {flag} or {variable}, not both"),
            (None, None) => bail!("a Slack token is missing: set {flag} or {variable}"),
            (Some(path), None) => {
                let token = std::fs::read_to_string(path)
                    .with_context(|| format!("read {flag} {}", path.display()))?;
                (token, flag)
            }
            // The error of `std::env::var` would print the value.
            (None, Some(value)) => match value.into_string() {
                Ok(token) => (token, variable),
                Err(_) => bail!("the token in {variable} is not valid text"),
            },
        };
        let token = token.trim();
        if token.is_empty() {
            bail!("the token from {source} is empty");
        }
        Ok(token.to_owned())
    }
}

/// Take the tokens out of this process's environment, so that programs it starts don't get them.
///
/// The variables stay, empty: a local worker loads the same `.env` file as the gateway, which
/// fills in only variables that aren't set.
///
/// Call it while the process has one thread, because another could be reading the environment.
pub fn clear_token_variables() {
    for source in [BOT_TOKEN, APP_TOKEN] {
        std::env::set_var(source.variable, "");
    }
}

fn check_web_url(value: &str) -> Result<String> {
    // The errors leave out the value, because it may have a password.
    let url = Url::parse(value).context("--web-url is not a URL")?;
    // `localhost:8000` parses too, with `localhost` as its scheme.
    if !matches!(url.scheme(), "http" | "https") {
        bail!("--web-url must start with http:// or https://");
    }
    let has_user = !url.username().is_empty() || url.password().is_some();
    if has_user || url.query().is_some() || url.fragment().is_some() {
        bail!("--web-url must have no user name, password, query or fragment");
    }
    Ok(url.as_str().trim_end_matches('/').to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _;
    use std::path::{Path, PathBuf};
    use tempfile::TempDir;

    const BOT: &str = "xoxb-bot-secret";
    const APP: &str = "xapp-app-secret";

    struct TokenFiles {
        dir: TempDir,
    }

    impl TokenFiles {
        fn new() -> Self {
            harnx_core::require_nextest();
            let files = Self {
                dir: tempfile::tempdir().unwrap(),
            };
            std::fs::write(files.bot(), BOT).unwrap();
            std::fs::write(files.app(), APP).unwrap();
            files
        }

        fn bot(&self) -> PathBuf {
            self.dir.path().join("bot")
        }

        fn app(&self) -> PathBuf {
            self.dir.path().join("app")
        }

        fn parse(&self, extra: &[&str]) -> Result<Cli, clap::Error> {
            parse(
                &[
                    ("--bot-token-file", &self.bot()),
                    ("--app-token-file", &self.app()),
                ],
                extra,
            )
        }

        fn settings(&self, extra: &[&str]) -> Settings {
            Settings::from_cli(&self.parse(extra).unwrap()).unwrap()
        }
    }

    fn parse(token_files: &[(&str, &Path)], extra: &[&str]) -> Result<Cli, clap::Error> {
        let mut args = vec!["harnx-slack-gateway", "--default-agent", "helper"];
        for (flag, path) in token_files {
            args.extend([*flag, path.to_str().unwrap()]);
        }
        args.extend(extra);
        Cli::try_parse_from(args)
    }

    fn settings_error(token_files: &[(&str, &Path)]) -> String {
        let cli = parse(token_files, &[]).unwrap();
        refusal(&cli)
    }

    fn refusal(cli: &Cli) -> String {
        format!("{:#}", Settings::from_cli(cli).unwrap_err())
    }

    #[test]
    fn defaults_match_the_documented_ones() {
        let settings = TokenFiles::new().settings(&[]);
        assert_eq!(settings.cluster, harnx_runtime::config::LOCAL_CLUSTER_KEY);
        assert_eq!(settings.default_agent, "helper");
        assert_eq!(settings.web_url, None);
        assert_eq!(settings.access_rules, None);
        assert!(!settings.open_access);
        assert_eq!(settings.max_threads, 50);
        assert_eq!(settings.connections, 2);
        assert_eq!(settings.slack_api_url, None);
    }

    #[test]
    fn every_setting_can_come_from_the_environment() {
        let files = TokenFiles::new();
        std::env::set_var("HARNX_SLACK_BOT_TOKEN_FILE", files.bot());
        std::env::set_var("HARNX_SLACK_APP_TOKEN", APP);
        for (name, value) in [
            ("HARNX_SLACK_CLUSTER", "shared"),
            ("HARNX_SLACK_DEFAULT_AGENT", "coder"),
            ("HARNX_SLACK_WEB_URL", "https://harnx.example.com/"),
            ("HARNX_ACCESS_RULES", "rules.yaml"),
            ("HARNX_SLACK_ALLOW_EVERYONE", "true"),
            ("HARNX_SLACK_MAX_THREADS", "7"),
            ("HARNX_SLACK_CONNECTIONS", "3"),
        ] {
            std::env::set_var(name, value);
        }

        let cli = Cli::try_parse_from(["harnx-slack-gateway"]).unwrap();
        let settings = Settings::from_cli(&cli).unwrap();
        assert_eq!(settings.bot_token, BOT);
        assert_eq!(settings.app_token, APP);
        assert_eq!(settings.cluster, "shared");
        assert_eq!(settings.default_agent, "coder");
        assert_eq!(
            settings.web_url.as_deref(),
            Some("https://harnx.example.com")
        );
        assert_eq!(settings.access_rules, Some("rules.yaml".into()));
        assert!(settings.open_access);
        assert_eq!(settings.max_threads, 7);
        assert_eq!(settings.connections, 3);
    }

    #[test]
    fn token_file_is_trimmed() {
        let files = TokenFiles::new();
        std::fs::write(files.bot(), format!("  {BOT}\r\n")).unwrap();
        assert_eq!(files.settings(&[]).bot_token, BOT);
    }

    #[test]
    fn both_token_file_and_value_is_an_error() {
        let files = TokenFiles::new();
        std::env::set_var("HARNX_SLACK_APP_TOKEN", APP);
        let error = settings_error(&[
            ("--bot-token-file", &files.bot()),
            ("--app-token-file", &files.app()),
        ]);
        assert!(error.contains("--app-token-file"), "{error}");
        assert!(error.contains("HARNX_SLACK_APP_TOKEN"), "{error}");
        assert!(!error.contains(APP), "{error}");
    }

    #[test]
    fn an_empty_variable_does_not_conflict_with_a_token_file() {
        let files = TokenFiles::new();
        std::env::set_var("HARNX_SLACK_BOT_TOKEN", "");
        assert_eq!(files.settings(&[]).bot_token, BOT);
    }

    #[test]
    fn missing_token_names_both_ways_to_give_it() {
        let files = TokenFiles::new();
        let error = settings_error(&[("--bot-token-file", &files.bot())]);
        assert!(error.contains("--app-token-file"), "{error}");
        assert!(error.contains("HARNX_SLACK_APP_TOKEN"), "{error}");
    }

    #[test]
    fn empty_token_is_an_error() {
        let files = TokenFiles::new();
        std::fs::write(files.bot(), " \n").unwrap();
        let error = settings_error(&[
            ("--bot-token-file", &files.bot()),
            ("--app-token-file", &files.app()),
        ]);
        assert!(error.contains("--bot-token-file"), "{error}");
        assert!(error.contains("empty"), "{error}");

        std::env::set_var("HARNX_SLACK_BOT_TOKEN", "");
        let error = settings_error(&[("--app-token-file", &files.app())]);
        assert!(error.contains("HARNX_SLACK_BOT_TOKEN"), "{error}");
        assert!(error.contains("empty"), "{error}");
    }

    #[test]
    fn an_unreadable_token_file_is_named() {
        let files = TokenFiles::new();
        std::fs::remove_file(files.app()).unwrap();
        let error = settings_error(&[
            ("--bot-token-file", &files.bot()),
            ("--app-token-file", &files.app()),
        ]);
        assert!(error.contains(files.app().to_str().unwrap()), "{error}");
    }

    #[test]
    fn connections_must_be_1_to_10() {
        let files = TokenFiles::new();
        for refused in ["0", "11"] {
            let error = files.parse(&["--connections", refused]).unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
        }
        for accepted in [1, 10] {
            let settings = files.settings(&["--connections", &accepted.to_string()]);
            assert_eq!(settings.connections, accepted);
        }
    }

    #[test]
    fn max_threads_must_be_a_number_that_can_work() {
        let files = TokenFiles::new();
        let too_many = (Semaphore::MAX_PERMITS + 1).to_string();
        for refused in ["0", &too_many] {
            let error = files.parse(&["--max-threads", refused]).unwrap_err();
            assert_eq!(error.kind(), clap::error::ErrorKind::ValueValidation);
        }
        for accepted in [1, Semaphore::MAX_PERMITS] {
            let settings = files.settings(&["--max-threads", &accepted.to_string()]);
            assert_eq!(settings.max_threads, accepted);
        }
    }

    #[test]
    fn web_url_must_be_http() {
        let files = TokenFiles::new();
        for refused in ["localhost:8000", "ftp://example.com", "not a url"] {
            let cli = files.parse(&["--web-url", refused]).unwrap();
            let error = refusal(&cli);
            assert!(error.contains("--web-url"), "{error}");
        }
    }

    /// People in Slack would see them in every link, and the log would have them too.
    #[test]
    fn web_url_takes_no_secrets() {
        let files = TokenFiles::new();
        for refused in [
            "https://private@example.com",
            "https://:private@example.com",
            "https://example.com/?key=private",
            "https://example.com/#private",
            "https://user:private@example.com:port",
            "ftp://user:private@example.com",
        ] {
            let cli = files.parse(&["--web-url", refused]).unwrap();
            let error = refusal(&cli);
            assert!(error.contains("--web-url"), "{error}");
            assert!(!error.contains("private"), "{error}");
        }
    }

    #[test]
    fn debug_output_hides_tokens() {
        let settings = TokenFiles::new().settings(&[]);
        let debug = format!("{settings:?}");
        assert!(debug.contains("helper"), "{debug}");
        assert!(!debug.contains(BOT), "{debug}");
        assert!(!debug.contains(APP), "{debug}");
    }
}
