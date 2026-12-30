// SPDX-License-Identifier: MIT OR Apache-2.0

//! [`RuntimeSettings`] from the command line.

use super::{
    AttachmentSettings, ModeSettings, OAuthSettings, RuntimeSettings, StoreSettings, PROBE_TIMEOUT,
    SINGLE_USER_STORE,
};
use crate::{
    auth::{config::AuthConfig, AuthOptions},
    config::{default_github_token_file, default_store_dir, Cli, StoreKind, LOCAL_ADDR},
    listener::Bounds,
    plan_source::PlanRoots,
};
use anyhow::{bail, ensure, Context};
use std::{net::SocketAddr, path::PathBuf};
use url::Url;

/// Startup settings from the command line. `--auth-config` selects OAuth mode; without it,
/// local mode refuses the options that only make sense with GitHub OAuth.
pub async fn settings_from_cli(mut cli: Cli) -> anyhow::Result<RuntimeSettings> {
    check_store_options(&cli)?;
    let policy = cli.review.policy();
    let public_base = cli.public_base.take();
    let attachments = AttachmentSettings {
        base: cli.attachment_base.take(),
        addr: cli.attachment_addr.take(),
    };
    let chosen = match cli.auth_config.take() {
        None => local_mode(&mut cli, public_base.is_some(), &attachments)?,
        Some(path) => oauth_mode(&mut cli, &path, public_base.as_ref()).await?,
    };
    Ok(RuntimeSettings {
        addr: chosen.addr,
        public_base,
        service: cli.service_config()?,
        store: chosen.store,
        policy,
        bounds: Bounds::default(),
        endpoints: None,
        mode: chosen.mode,
        attachments,
    })
}

/// The per-mode part of [`RuntimeSettings`].
struct ChosenMode {
    addr: SocketAddr,
    store: StoreSettings,
    mode: ModeSettings,
}

/// The file store works for one user on one host, with no harnx sessions to deliver to.
fn check_store_options(cli: &Cli) -> anyhow::Result<()> {
    let files = cli.store == StoreKind::Files;
    ensure!(
        files || cli.store_dir.is_none(),
        "--store-dir needs --store files (HARNX_REVIEW_STORE_DIR, HARNX_REVIEW_STORE)"
    );
    ensure!(
        files || !cli.mcp_stdio,
        "--mcp-stdio needs --store files (HARNX_REVIEW_STORE)"
    );
    ensure!(
        files || cli.plan_dir.is_empty(),
        "--plan-dir needs --store files (HARNX_REVIEW_STORE)"
    );
    ensure!(!files || cli.auth_config.is_none(), SINGLE_USER_STORE);
    ensure!(
        !files || cli.session_cluster.is_none(),
        "--session-cluster needs --store nats (HARNX_REVIEW_SESSION_CLUSTER, HARNX_REVIEW_STORE)"
    );
    Ok(())
}

fn local_store(cli: &mut Cli) -> anyhow::Result<StoreSettings> {
    match cli.store {
        StoreKind::Nats => crate::nats::endpoint_from_env()
            .context("local mode stores reviews in the harnx NATS server")
            .map(StoreSettings::Nats),
        StoreKind::Files => {
            let dir = cli.store_dir.take().map_or_else(default_store_dir, Ok)?;
            // Here, so that a bad --plan-dir fails before anything is bound or created.
            let plan_roots = PlanRoots::open(&std::env::current_dir()?, &cli.plan_dir)?;
            Ok(StoreSettings::Files { dir, plan_roots })
        }
    }
}

fn local_mode(
    cli: &mut Cli,
    public_base: bool,
    attachments: &AttachmentSettings,
) -> anyhow::Result<ChosenMode> {
    if attachments.base.is_some() {
        bail!("local mode (no --auth-config) serves plan attachments from a second loopback port; remove --attachment-base (HARNX_REVIEW_ATTACHMENT_BASE)");
    }
    let token_file = local_token_file(cli, public_base)?;
    Ok(ChosenMode {
        addr: LOCAL_ADDR,
        store: local_store(cli)?,
        mode: ModeSettings::Local {
            token_file,
            probe_timeout: PROBE_TIMEOUT,
        },
    })
}

async fn oauth_mode(
    cli: &mut Cli,
    auth_config: &std::path::Path,
    public_base: Option<&Url>,
) -> anyhow::Result<ChosenMode> {
    // The auth config first, so a config with the removed NATS keys gets its targeted error
    // even when `HARNX_NATS_URL` isn't set yet.
    let config = AuthConfig::load(auth_config).await?;
    let nats = crate::nats::endpoint_from_env()
        .context("OAuth mode (--auth-config) takes its NATS server from HARNX_NATS_*")?;
    let backend = std::mem::take(&mut cli.github).into_backend()?;
    public_base
        .map(crate::config::validate_public_base)
        .transpose()?;
    Ok(ChosenMode {
        addr: crate::config::oauth_addr(cli),
        store: StoreSettings::Nats(nats),
        mode: ModeSettings::OAuth(Box::new(OAuthSettings {
            config,
            backend,
            options: AuthOptions::default(),
        })),
    })
}

fn local_token_file(cli: &mut Cli, public_base: bool) -> anyhow::Result<Option<PathBuf>> {
    // Argument parsing already refuses --addr without --auth-config.
    if cli.addr.is_some() {
        bail!("local mode runs without --auth-config and --addr");
    }
    if public_base {
        bail!("local mode (no --auth-config) derives its public base from the bound address; remove --public-base (HARNX_REVIEW_PUBLIC_BASE)");
    }
    let github = &cli.github;
    if github.github_app_id.is_some()
        || github.github_installation_id.is_some()
        || github.github_private_key_file.is_some()
    {
        bail!("local mode (no --auth-config) authenticates with a personal access token (HARNX_REVIEW_GITHUB_TOKEN_FILE), not GitHub App credentials");
    }
    let given = cli.github.github_token_file.take();
    Ok(given.or_else(default_github_token_file))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::{clear_cli_env, EnvGuard, ENV_LOCK};
    use clap::Parser;

    /// [`settings_from_cli`] for these arguments, with no ambient review or NATS settings.
    fn settings(args: &[&str]) -> anyhow::Result<RuntimeSettings> {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _env = clear_cli_env();
        let _nats = EnvGuard::remove("HARNX_NATS_URL");
        let cli = Cli::try_parse_from([&["harnx-review"], args].concat())?;
        tokio::runtime::Runtime::new()?.block_on(settings_from_cli(cli))
    }

    fn store_dir(args: &[&str]) -> PathBuf {
        match settings(args).unwrap().store {
            StoreSettings::Files { dir, .. } => dir,
            StoreSettings::Nats(_) => panic!("expected the file store"),
        }
    }

    #[test]
    fn file_store_settings_need_no_nats_environment() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        assert_eq!(
            store_dir(&["--store", "files", "--store-dir", path]),
            dir.path()
        );
        assert_eq!(
            store_dir(&["--store", "files"]),
            default_store_dir().unwrap()
        );
        let error = settings(&[]).err().expect("the NATS store needs a server");
        assert!(format!("{error:#}").contains("HARNX_NATS_URL"), "{error:#}");
    }

    #[test]
    fn local_mode_uses_the_default_token_file_unless_one_is_given() {
        let token_file = |args: &[&str]| match settings(args).unwrap().mode {
            ModeSettings::Local { token_file, .. } => token_file,
            ModeSettings::OAuth(_) => panic!("expected local mode"),
        };
        let default = token_file(&["--store", "files"]).expect("a default token file");
        assert!(
            default.ends_with("harnx-review/github-token"),
            "{default:?}"
        );
        let given = ["--store", "files", "--github-token-file", "/given/token"];
        assert_eq!(token_file(&given), Some("/given/token".into()));
    }

    #[test]
    fn mcp_stdio_needs_the_file_store() {
        for args in [&["--mcp-stdio"][..], &["--mcp-stdio", "--store", "nats"]] {
            let error = settings(args).err().expect("refused").to_string();
            assert_eq!(
                error,
                "--mcp-stdio needs --store files (HARNX_REVIEW_STORE)"
            );
        }
        settings(&["--mcp-stdio", "--store", "files"]).unwrap();
    }

    #[test]
    fn the_plugin_mcp_entries_start_the_server() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path().to_str().unwrap();
        // Claude Code expands `${HOME}` in its file. Codex passes arguments as written.
        let claude = include_str!("../../../../plugins/harnx-review/.mcp.json");
        let codex = include_str!("../../../../plugins/harnx-review/mcp.json");
        // Without this entry Codex loads Claude Code's file, `${HOME}` and all.
        let manifest = include_str!("../../../../plugins/harnx-review/.codex-plugin/plugin.json");
        let manifest: serde_json::Value = serde_json::from_str(manifest).unwrap();
        assert_eq!(manifest["mcpServers"], "./mcp.json");
        for (file, text) in [(".mcp.json", claude), ("mcp.json", codex)] {
            let config: serde_json::Value = serde_json::from_str(text).unwrap();
            let entry = &config["mcpServers"]["harnx-review"];
            assert_eq!(entry["command"], "harnx-review", "{file}");
            assert!(entry.get("env").is_none(), "{file}");
            let args: Vec<String> = serde_json::from_value(entry["args"].clone()).unwrap();
            // Expanded after parsing: a Windows path's backslashes are not valid JSON escapes.
            let args: Vec<String> = args
                .iter()
                .map(|arg| arg.replace("${HOME}", home))
                .collect();
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            assert!(!args.iter().any(|arg| arg.contains("${")), "{file}");
            assert!(args.contains(&"--mcp-stdio"), "{file}");
            let store = settings(&args).unwrap().store;
            assert!(matches!(store, StoreSettings::Files { .. }), "{file}");
        }
    }

    #[test]
    fn the_plugin_review_skill_says_how_to_read_verdicts() {
        let skill = include_str!("../../../../plugins/harnx-review/skills/review/SKILL.md")
            .replace("\r\n", "\n");
        let (front, body) = skill
            .strip_prefix("---\n")
            .and_then(|rest| rest.split_once("\n---\n"))
            .expect("front matter");
        for field in ["name: review", "description: "] {
            assert!(front.lines().any(|line| line.starts_with(field)), "{field}");
        }
        let section = body.split("\n## ").find(|part| part.starts_with("5. "));
        let section = section.expect("the step about answering feedback");
        for token in [
            "submissions",
            "reviewers",
            "verdict",
            "approve",
            "request_changes",
            "comment",
            "approval_note",
            "current_plan_version",
            "selected: []",
        ] {
            assert!(section.contains(&format!("`{token}`")), "{token}");
        }
    }

    #[test]
    fn plan_dir_needs_the_file_store() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().to_str().unwrap();
        let args = ["--plan-dir", dir, "--plan-dir", dir];
        let error = settings(&args).err().expect("refused").to_string();
        assert_eq!(error, "--plan-dir needs --store files (HARNX_REVIEW_STORE)");
        // Also without the tools, to serve the plans that another process linked.
        settings(&[&args[..], &["--store", "files"]].concat()).unwrap();
        settings(&[&args[..], &["--store", "files", "--mcp-stdio"]].concat()).unwrap();
    }

    #[test]
    fn file_store_refuses_hosted_and_harnx_only_options() {
        for (args, message) in [
            (
                &["--store", "files", "--auth-config", "auth.json"][..],
                "the file store is single-user: remove --auth-config or use --store nats",
            ),
            (
                &["--store-dir", "/s"][..],
                "--store-dir needs --store files",
            ),
            (
                &["--store", "files", "--session-cluster", "east"][..],
                "--session-cluster needs --store nats",
            ),
        ] {
            let error = settings(args).err().expect("refused").to_string();
            assert!(error.contains(message), "{args:?}: {error}");
        }
    }
}
