// SPDX-License-Identifier: MIT OR Apache-2.0

use crate::policy;
use std::{net::SocketAddr, path::PathBuf, time::Duration};

use anyhow::{bail, Context};
use clap::{Parser, ValueEnum};
use url::Url;

use crate::model::RepoName;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum SourceMode {
    #[default]
    GithubOnly,
    ConfiguredLocal,
}

#[derive(Clone, Debug)]
pub struct LocalRepo {
    pub repo: RepoName,
    pub expected_id: u64,
    pub path: PathBuf,
}

impl std::str::FromStr for LocalRepo {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> anyhow::Result<Self> {
        let (binding, path) = value
            .split_once('=')
            .context("use owner/repo@repository-id=path")?;
        let (name, id) = binding
            .rsplit_once('@')
            .context("local repository requires immutable GitHub id")?;
        let (owner, repo) = name
            .split_once('/')
            .context("use owner/repo@repository-id=path")?;
        let expected_id = id.parse()?;
        if expected_id == 0 || path.is_empty() {
            bail!("invalid local repository binding");
        }
        Ok(Self {
            repo: RepoName::new(owner, repo)?,
            expected_id,
            path: path.into(),
        })
    }
}

#[derive(Clone, Debug)]
pub struct Limits {
    pub git_timeout: Duration,
    pub git_processes: usize,
    pub git_output_bytes: usize,
    pub max_file_bytes: usize,
    pub max_files: usize,
    pub max_tree_files: usize,
    pub max_worktree_bytes: u64,
    pub max_repo_bytes: u64,
    pub max_cache_bytes: u64,
    pub max_repositories: usize,
    pub cache_idle_ttl: Duration,
    pub fetch_interval: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            git_timeout: Duration::from_secs(policy::GIT_TIMEOUT_SECONDS),
            git_processes: policy::GIT_PROCESSES,
            git_output_bytes: policy::GIT_OUTPUT_BYTES,
            max_file_bytes: policy::RENDER_FILE_BYTES,
            max_files: policy::COMPARE_FILES,
            max_tree_files: policy::TREE_FILES,
            max_worktree_bytes: policy::WORKTREE_BYTES,
            max_repo_bytes: policy::REPOSITORY_BYTES,
            max_cache_bytes: policy::CACHE_BYTES,
            max_repositories: policy::CACHE_REPOSITORIES,
            cache_idle_ttl: Duration::from_secs(policy::CACHE_IDLE_SECONDS),
            fetch_interval: Duration::from_secs(policy::FETCH_INTERVAL_SECONDS),
        }
    }
}

impl Limits {
    pub fn validate(&self) -> anyhow::Result<()> {
        let zero_counts = [
            self.git_processes,
            self.git_output_bytes,
            self.max_file_bytes,
            self.max_files,
            self.max_tree_files,
            self.max_repositories,
        ]
        .contains(&0);
        let zero_storage = [self.max_worktree_bytes, self.max_repo_bytes].contains(&0);
        if zero_counts
            || zero_storage
            || self.max_cache_bytes < self.max_repo_bytes
            || self.git_timeout.is_zero()
            || self.cache_idle_ttl.is_zero()
        {
            bail!("resource limits must be positive; cache size must cover repository size");
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct ServiceConfig {
    pub public_base: Url,
    pub cache_root: PathBuf,
    pub source_mode: SourceMode,
    pub local_repos: Vec<LocalRepo>,
    /// A root only discovers checkouts listed by immutable-id local-repo bindings.
    pub local_root: Option<PathBuf>,
    pub web_assets: Option<PathBuf>,
    pub limits: Limits,
    pub askpass: PathBuf,
    /// The local-mode cache base (the user's cache directory or `--local-cache-base`) when
    /// `cache_root` lies beneath it. It may be group-writable when the user owns it and its
    /// group is the user's private group; see `cache::privacy::prepare_root_in_owned`. `None`
    /// keeps the strict ancestor rule.
    pub owned_cache_base: Option<PathBuf>,
}

impl ServiceConfig {
    pub fn validate(&mut self) -> anyhow::Result<()> {
        validate_public_base(&self.public_base)?;
        let path = format!("{}/", self.public_base.path().trim_end_matches('/'));
        self.public_base.set_path(&path);
        for (i, local) in self.local_repos.iter().enumerate() {
            local.repo.validate()?;
            if self.local_repos[..i]
                .iter()
                .any(|l| l.repo == local.repo || l.expected_id == local.expected_id)
            {
                bail!("duplicate local repository binding");
            }
        }
        self.limits.validate()
    }

    pub fn prefix(&self) -> &str {
        self.public_base.path().trim_end_matches('/')
    }
}

/// Credential material is read from files, never accepted in process arguments.
#[derive(Parser, Debug)]
#[command(
    version,
    about = "Standalone GitHub diff review service (content disabled until auth is configured)"
)]
pub struct Cli {
    #[command(flatten)]
    pub review: crate::reviews::ReviewOptions,
    #[arg(long, env = "HARNX_REVIEW_AUTH_CONFIG")]
    pub auth_config: Option<PathBuf>,
    /// Run as a per-session local tool server: loopback only, no OAuth, the browser acts as the
    /// GitHub token's owner, and reviews are stored in the NATS named by HARNX_NATS_*.
    #[arg(long, env = "HARNX_REVIEW_LOCAL_MODE")]
    pub local_mode: bool,
    /// Serve the `reviews` harnx tools (link, reply, resolve) over the --auth-config NATS
    /// connection. Local mode always serves them.
    #[arg(long, env = "HARNX_REVIEW_HARNX_TOOLS")]
    pub harnx_tools: bool,
    /// harnx cluster whose workers hold the sessions `reviews_link` links. Without it, only
    /// sessions on frontend-local workers can be linked.
    #[arg(long, env = "HARNX_REVIEW_SESSION_CLUSTER")]
    pub session_cluster: Option<String>,
    #[arg(long, env = "HARNX_REVIEW_ADDR", default_value = "127.0.0.1:8086")]
    pub addr: SocketAddr,
    /// Default http://127.0.0.1:8086/. Local mode derives it from the bound address instead.
    #[arg(long, env = "HARNX_REVIEW_PUBLIC_BASE")]
    pub public_base: Option<Url>,
    /// Default .harnx-review-cache. Local mode defaults to a per-process directory under the
    /// user cache directory.
    #[arg(long, env = "HARNX_REVIEW_CACHE_ROOT")]
    pub cache_root: Option<PathBuf>,
    /// Local mode only: keep the per-process cache roots under this directory instead of the
    /// user cache directory. Unlike --cache-root, several instances can share it.
    #[arg(
        long,
        env = "HARNX_REVIEW_LOCAL_CACHE_BASE",
        requires = "local_mode",
        conflicts_with = "cache_root"
    )]
    pub local_cache_base: Option<PathBuf>,
    #[arg(long, value_enum, default_value = "github-only")]
    pub source_mode: SourceMode,
    #[arg(long)]
    pub local_repo: Vec<LocalRepo>,
    #[arg(long)]
    pub local_root: Option<PathBuf>,
    /// Path to built review-web assets (default: <data_dir>/review-web-assets if present, XDG-aware)
    #[arg(long, env = "HARNX_REVIEW_WEB_ASSETS")]
    pub web_assets: Option<PathBuf>,
    #[command(flatten)]
    pub github: GithubArgs,
    #[arg(long, default_value_t = 4)]
    pub git_processes: usize,
    #[arg(long, default_value_t = 120)]
    pub git_timeout_seconds: u64,
    #[arg(long, default_value_t = 1_048_576)]
    pub max_file_bytes: usize,
    #[arg(long, default_value_t = 2000)]
    pub max_files: usize,
    #[arg(long, default_value_t = 128)]
    pub max_repositories: usize,
    #[arg(long, default_value_t = 2_147_483_648)]
    pub max_repo_bytes: u64,
    #[arg(long, default_value_t = 10_737_418_240)]
    pub max_cache_bytes: u64,
    #[arg(long, default_value_t = 604800)]
    pub cache_idle_seconds: u64,
}

const DEFAULT_PUBLIC_BASE: &str = "http://127.0.0.1:8086/";
const DEFAULT_CACHE_ROOT: &str = ".harnx-review-cache";

impl Cli {
    pub fn service_config(self) -> anyhow::Result<ServiceConfig> {
        let web_assets = self.web_assets.or_else(default_web_assets_dir);
        let public_base = match self.public_base {
            Some(base) => base,
            None => DEFAULT_PUBLIC_BASE.parse()?,
        };
        let mut config = ServiceConfig {
            public_base,
            cache_root: self
                .cache_root
                .unwrap_or_else(|| PathBuf::from(DEFAULT_CACHE_ROOT)),
            source_mode: self.source_mode,
            local_repos: self.local_repo,
            local_root: self.local_root,
            web_assets,
            askpass: std::env::current_exe()?,
            owned_cache_base: None,
            limits: Limits {
                git_processes: self.git_processes,
                git_timeout: Duration::from_secs(self.git_timeout_seconds),
                max_file_bytes: self.max_file_bytes,
                max_files: self.max_files,
                max_repositories: self.max_repositories,
                max_repo_bytes: self.max_repo_bytes,
                max_cache_bytes: self.max_cache_bytes,
                cache_idle_ttl: Duration::from_secs(self.cache_idle_seconds),
                ..Limits::default()
            },
        };
        config.validate()?;
        Ok(config)
    }
}

fn default_web_assets_dir() -> Option<PathBuf> {
    let data_dir = if let Some(v) = std::env::var_os("HARNX_DATA_DIR").filter(|v| !v.is_empty()) {
        PathBuf::from(v)
    } else if let Some(v) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(v).join("harnx")
    } else {
        dirs::data_dir()?.join("harnx")
    };
    let dir = data_dir.join("review-web-assets");
    dir.join("index.html").is_file().then_some(dir)
}

pub(crate) fn validate_public_base(base: &Url) -> anyhow::Result<()> {
    let loopback = matches!(base.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !(base.scheme() == "https" || base.scheme() == "http" && loopback)
        || !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
        || base.path().contains(['{', '}', '*', '\\'])
        || base
            .path_segments()
            .is_some_and(|mut s| s.any(|p| p.contains('%')))
    {
        bail!(
            "public base must be HTTPS (or loopback HTTP), without credentials, query or fragment"
        );
    }
    Ok(())
}

#[derive(clap::Args, Debug, Default)]
pub struct GithubArgs {
    #[arg(
        long,
        env = "HARNX_REVIEW_GITHUB_TOKEN_FILE",
        conflicts_with = "github_app_id"
    )]
    pub github_token_file: Option<PathBuf>,
    #[arg(
        long,
        env = "HARNX_REVIEW_GITHUB_APP_ID",
        requires = "github_private_key_file"
    )]
    pub github_app_id: Option<String>,
    /// Optional. Without it, each repository's installation is looked up with the App JWT.
    #[arg(
        long,
        env = "HARNX_REVIEW_GITHUB_INSTALLATION_ID",
        requires = "github_app_id"
    )]
    pub github_installation_id: Option<u64>,
    #[arg(
        long,
        env = "HARNX_REVIEW_GITHUB_PRIVATE_KEY_FILE",
        requires = "github_app_id"
    )]
    pub github_private_key_file: Option<PathBuf>,
}

impl GithubArgs {
    pub fn into_backend(mut self) -> anyhow::Result<crate::github::Backend> {
        match (
            self.github_token_file.take(),
            self.github_app_id.take(),
            self.github_installation_id.take(),
            self.github_private_key_file.take(),
        ) {
            (Some(path), None, None, None) => Ok(crate::github::Backend::PatFile(path)),
            (None, Some(app_id), installation_id, Some(private_key_file)) => {
                Ok(crate::github::Backend::App {
                    app_id,
                    installation_id,
                    private_key_file,
                })
            }
            _ => anyhow::bail!("configure GitHub token file or complete GitHub App credentials"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct EnvGuard {
        key: &'static str,
        prev: Option<OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let prev = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, prev }
        }

        fn remove(key: &'static str) -> Self {
            let prev = std::env::var_os(key);
            std::env::remove_var(key);
            Self { key, prev }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var(self.key, v),
                None => std::env::remove_var(self.key),
            }
        }
    }

    #[test]
    fn github_app_installation_id_is_optional() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        // Clap reads these too; an ambient value would make the invalid cases parse.
        let _env = [
            "HARNX_REVIEW_GITHUB_TOKEN_FILE",
            "HARNX_REVIEW_GITHUB_APP_ID",
            "HARNX_REVIEW_GITHUB_INSTALLATION_ID",
            "HARNX_REVIEW_GITHUB_PRIVATE_KEY_FILE",
        ]
        .map(EnvGuard::remove);
        let parse = |extra: &[&str]| {
            let mut args = vec![
                "harnx-review",
                "--github-app-id",
                "123",
                "--github-private-key-file",
                "/keys/app.pem",
            ];
            args.extend_from_slice(extra);
            Cli::try_parse_from(args)
                .unwrap()
                .github
                .into_backend()
                .unwrap()
        };
        let crate::github::Backend::App {
            installation_id, ..
        } = parse(&[])
        else {
            panic!("expected App backend");
        };
        assert_eq!(installation_id, None);
        let crate::github::Backend::App {
            installation_id, ..
        } = parse(&["--github-installation-id", "456"])
        else {
            panic!("expected App backend");
        };
        assert_eq!(installation_id, Some(456));
        assert!(Cli::try_parse_from(["harnx-review", "--github-app-id", "123"]).is_err());
        assert!(Cli::try_parse_from([
            "harnx-review",
            "--github-installation-id",
            "456",
            "--github-private-key-file",
            "/keys/app.pem"
        ])
        .is_err());
    }

    #[test]
    fn default_web_assets_resolves_installed_data_dir_when_present() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let _env = EnvGuard::set("HARNX_DATA_DIR", dir.path().to_str().unwrap());
        assert_eq!(default_web_assets_dir(), None);

        let assets = dir.path().join("review-web-assets");
        std::fs::create_dir_all(&assets).unwrap();
        std::fs::write(assets.join("index.html"), "<html></html>").unwrap();
        assert_eq!(default_web_assets_dir(), Some(assets));
    }
}
