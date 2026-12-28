// SPDX-License-Identifier: MIT OR Apache-2.0

mod base;
mod limits;

use crate::policy;
pub(crate) use base::{attachment_base, public_base, validate_public_base};
pub use limits::Limits;
use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::PathBuf,
    time::Duration,
};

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

/// Where reviews and viewed state are kept.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, ValueEnum)]
pub enum StoreKind {
    /// The harnx NATS server, which also serves the `reviews` tools.
    #[default]
    Nats,
    /// A directory on this host. Needs no NATS server; local mode only.
    Files,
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
}

impl ServiceConfig {
    pub fn validate(&mut self) -> anyhow::Result<()> {
        self.public_base = public_base(self.public_base.clone())?;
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
    about = "GitHub diff and harnx plan review service, served as the `reviews` harnx tool server",
    after_help = "Run `harnx-review wait --help` for the command that waits for submitted feedback."
)]
pub struct Cli {
    #[command(flatten)]
    pub review: crate::reviews::ReviewOptions,
    /// GitHub OAuth configuration. With it, harnx-review runs in OAuth mode: browsers sign in
    /// with GitHub, and --addr and --public-base choose where it is served. Without it, it runs
    /// in local mode: loopback on a random port, acting as the GitHub token's owner.
    #[arg(long, env = "HARNX_REVIEW_AUTH_CONFIG")]
    pub auth_config: Option<PathBuf>,
    /// harnx cluster whose workers hold the sessions `reviews_link` links. Without it, only
    /// sessions on frontend-local workers can be linked.
    #[arg(long, env = "HARNX_REVIEW_SESSION_CLUSTER")]
    pub session_cluster: Option<String>,
    /// Where reviews are kept. `files` runs without NATS, in local mode only, and serves the
    /// `reviews` tools only with --mcp-stdio.
    #[arg(long, value_enum, env = "HARNX_REVIEW_STORE", default_value = "nats")]
    pub store: StoreKind,
    /// Directory for --store files, default `harnx-review/store` under the local user data
    /// directory.
    /// Every harnx-review process on a host may share one; keep it on a local filesystem.
    #[arg(long, env = "HARNX_REVIEW_STORE_DIR")]
    pub store_dir: Option<PathBuf>,
    /// Serve the reviews tools over MCP on stdin and stdout, for one agent session. Needs
    /// --store files. The process exits when stdin closes.
    #[arg(long)]
    pub mcp_stdio: bool,
    /// Another directory, besides the working directory, that plan files may be read from. Repeat
    /// it for more. Needs --store files.
    #[arg(long, value_name = "DIR")]
    pub plan_dir: Vec<PathBuf>,
    /// OAuth mode listen address, default 127.0.0.1:8086. Needs --auth-config: local mode always
    /// listens on 127.0.0.1 with a random port.
    #[arg(long, env = "HARNX_REVIEW_ADDR", requires = "auth_config")]
    pub addr: Option<SocketAddr>,
    /// OAuth mode browser URL, default `http://<bound address>/` (a loopback --addr only; a
    /// wildcard or public --addr needs this flag). Local mode derives it from the bound address
    /// and refuses this flag.
    #[arg(long, env = "HARNX_REVIEW_PUBLIC_BASE")]
    pub public_base: Option<Url>,
    /// OAuth mode origin for plan attachments, such as `https://attachments.review.example/`.
    /// Its host must differ from the public base's, so agent-written HTML never runs on the
    /// review UI's origin. Without it, OAuth mode serves no plan attachments. Local mode serves
    /// them from a second loopback port and refuses this flag.
    #[arg(long, env = "HARNX_REVIEW_ATTACHMENT_BASE", hide_env_values = true)]
    pub attachment_base: Option<Url>,
    /// Where the attachment listener binds, default 127.0.0.1:8087. Needs --attachment-base.
    #[arg(
        long,
        env = "HARNX_REVIEW_ATTACHMENT_ADDR",
        requires = "attachment_base"
    )]
    pub attachment_addr: Option<SocketAddr>,
    /// Default `harnx-review` under the user cache directory (a per-user temp directory when
    /// there is none). Every harnx-review process on a host may share one root; keep it on a
    /// local filesystem.
    #[arg(long, env = "HARNX_REVIEW_CACHE_ROOT")]
    pub cache_root: Option<PathBuf>,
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
    #[arg(long, default_value_t = policy::RENDER_FILE_BYTES)]
    pub max_file_bytes: usize,
    #[arg(long, default_value_t = 2000)]
    pub max_files: usize,
    #[arg(long, default_value_t = 128)]
    pub max_repositories: usize,
    #[arg(long, default_value_t = 2_147_483_648)]
    pub max_repo_bytes: u64,
    #[arg(long, default_value_t = 10_737_418_240)]
    pub max_cache_bytes: u64,
    #[arg(long, default_value_t = policy::CACHE_IDLE_SECONDS)]
    pub cache_idle_seconds: u64,
}

/// Stands in for the public base until the listener is bound and
/// [`crate::runtime::Runtime::start`] resolves the real one.
const UNBOUND_PUBLIC_BASE: &str = "http://127.0.0.1/";
/// Where OAuth mode listens without --addr.
pub const DEFAULT_OAUTH_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8086);
/// Where OAuth mode's attachment listener binds without --attachment-addr.
pub const DEFAULT_ATTACHMENT_ADDR: SocketAddr =
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8087);
/// Where local mode always listens: loopback, with a port the OS picks.
pub const LOCAL_ADDR: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);

/// The cache root without `--cache-root`: `harnx-review` under the OS user cache directory, or
/// under a per-user temp directory when there is none. The temp fallback has a predictable
/// name in a shared directory, so it is created private and refused when someone else owns it
/// or can write to it.
pub fn default_cache_root() -> anyhow::Result<PathBuf> {
    if let Some(dir) = dirs::cache_dir() {
        return Ok(dir.join("harnx-review"));
    }
    let base = user_temp_dir();
    claim_private_dir(&base)?;
    Ok(base.join("harnx-review"))
}

/// The file store's directory without `--store-dir`: `harnx-review/store` under the OS local user
/// data directory, which doesn't roam between machines on Windows: the store's lock files only
/// work on one host. Reviews must outlive a reboot, so there is no temp directory fallback.
pub fn default_store_dir() -> anyhow::Result<PathBuf> {
    let data = dirs::data_local_dir().context(
        "no local user data directory to keep reviews in; pass --store-dir (HARNX_REVIEW_STORE_DIR)",
    )?;
    Ok(data.join("harnx-review").join("store"))
}

/// Local mode's GitHub token file without `--github-token-file`: `harnx-review/github-token` under
/// the OS user config directory, or `None` when there is no such directory. It isn't in harnx's own
/// config directory, because agent sandboxes are often allowed to read that one. The file may not
/// exist.
pub fn default_github_token_file() -> Option<PathBuf> {
    Some(
        dirs::config_dir()?
            .join("harnx-review")
            .join("github-token"),
    )
}

/// A temp directory only this user uses. On Unix the temp dir is usually shared `/tmp`, where
/// another user's private `harnx-review` would block startup, so the name carries the uid.
/// Windows already gives each user their own temp dir.
// qual:allow(unsafe) — geteuid, which has no preconditions.
fn user_temp_dir() -> PathBuf {
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no preconditions and does not mutate process state.
        let uid = unsafe { libc::geteuid() };
        std::env::temp_dir().join(format!("harnx-review-{uid}"))
    }
    #[cfg(not(unix))]
    std::env::temp_dir()
}

/// Creates `path` as a `0700` directory, or accepts an existing one only when it is a real
/// directory (not a symlink) owned by this user that neither group nor others can write.
/// Another local user could otherwise pre-create the fallback and control what is in it.
// qual:allow(unsafe) — geteuid, which has no preconditions.
#[cfg(unix)]
fn claim_private_dir(path: &std::path::Path) -> anyhow::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    /// Owner-only access.
    const PRIVATE_DIR_MODE: u32 = 0o700;
    match std::fs::DirBuilder::new()
        .mode(PRIVATE_DIR_MODE)
        .create(path)
    {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error.into()),
    }
    let metadata = std::fs::symlink_metadata(path)?;
    // SAFETY: geteuid has no preconditions and does not mutate process state.
    let uid = unsafe { libc::geteuid() };
    anyhow::ensure!(
        metadata.is_dir() && metadata.uid() == uid && metadata.mode() & 0o022 == 0,
        "cache fallback {} must be a directory owned by this user that group and others cannot \
         write; remove it or pass --cache-root",
        path.display()
    );
    Ok(())
}

#[cfg(not(unix))]
fn claim_private_dir(_path: &std::path::Path) -> anyhow::Result<()> {
    Ok(())
}

/// The OAuth mode listen address: --addr, else [`DEFAULT_OAUTH_ADDR`].
pub fn oauth_addr(cli: &Cli) -> SocketAddr {
    cli.addr.unwrap_or(DEFAULT_OAUTH_ADDR)
}

impl Cli {
    pub fn service_config(self) -> anyhow::Result<ServiceConfig> {
        let web_assets = self.web_assets.or_else(default_web_assets_dir);
        let public_base = self
            .public_base
            .map_or_else(|| UNBOUND_PUBLIC_BASE.parse(), Ok)?;
        let mut config = ServiceConfig {
            public_base,
            cache_root: self.cache_root.map_or_else(default_cache_root, Ok)?,
            source_mode: self.source_mode,
            local_repos: self.local_repo,
            local_root: self.local_root,
            web_assets,
            askpass: std::env::current_exe()?,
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

#[derive(clap::Args, Debug, Default)]
pub struct GithubArgs {
    /// File holding a GitHub personal access token, default `harnx-review/github-token` under the
    /// user config directory in local mode. OAuth mode has no default.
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
    /// OAuth mode's credentials. There is no default, so that a hosted server without any fails at
    /// startup and not at each request.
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
pub(crate) mod tests {
    use super::*;
    use clap::CommandFactory;
    use std::ffi::OsString;
    use std::sync::Mutex;

    pub(crate) static ENV_LOCK: Mutex<()> = Mutex::new(());

    pub(crate) struct EnvGuard {
        key: OsString,
        prev: Option<OsString>,
    }

    /// Unsets the variable behind every [`Cli`] option until the guards are dropped. Hold
    /// [`ENV_LOCK`] meanwhile.
    pub(crate) fn clear_cli_env() -> Vec<EnvGuard> {
        Cli::command()
            .get_arguments()
            .filter_map(|arg| arg.get_env())
            .map(EnvGuard::remove)
            .collect()
    }

    impl EnvGuard {
        fn set(key: &'static str, value: &str) -> Self {
            let prev = std::env::var_os(key);
            std::env::set_var(key, value);
            Self {
                key: key.into(),
                prev,
            }
        }

        pub(crate) fn remove(key: impl Into<OsString>) -> Self {
            let key = key.into();
            let prev = std::env::var_os(&key);
            std::env::remove_var(&key);
            Self { key, prev }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => std::env::set_var(&self.key, v),
                None => std::env::remove_var(&self.key),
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

    /// Only Linux takes the config directory from `XDG_CONFIG_HOME`.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_token_file_defaults_to_the_config_directory() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let _env = EnvGuard::set("XDG_CONFIG_HOME", dir.path().to_str().unwrap());
        assert_eq!(
            default_github_token_file(),
            Some(dir.path().join("harnx-review/github-token"))
        );
    }

    #[test]
    fn store_defaults_to_nats_and_files_takes_a_directory() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _env = clear_cli_env();
        let cli = Cli::try_parse_from(["harnx-review"]).unwrap();
        assert_eq!((cli.store, cli.store_dir), (StoreKind::Nats, None));
        let cli =
            Cli::try_parse_from(["harnx-review", "--store", "files", "--store-dir", "/s"]).unwrap();
        assert_eq!(
            (cli.store, cli.store_dir),
            (StoreKind::Files, Some("/s".into()))
        );
        let _store = EnvGuard::set("HARNX_REVIEW_STORE", "files");
        let cli = Cli::try_parse_from(["harnx-review"]).unwrap();
        assert_eq!(cli.store, StoreKind::Files);
    }

    #[test]
    fn attachment_addr_requires_an_attachment_base() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _env = [
            "HARNX_REVIEW_GITHUB_TOKEN_FILE",
            "HARNX_REVIEW_ATTACHMENT_BASE",
            "HARNX_REVIEW_ATTACHMENT_ADDR",
        ]
        .map(EnvGuard::remove);
        let error = Cli::try_parse_from(["harnx-review", "--attachment-addr", "127.0.0.1:9000"])
            .unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        let cli = Cli::try_parse_from([
            "harnx-review",
            "--attachment-base",
            "https://files.example/",
            "--attachment-addr",
            "127.0.0.1:9000",
        ])
        .unwrap();
        assert_eq!(cli.attachment_addr, Some("127.0.0.1:9000".parse().unwrap()));
    }

    #[test]
    fn idle_ttl_defaults_to_the_policy_constant_and_the_flag_overrides_it() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _env = EnvGuard::remove("HARNX_REVIEW_GITHUB_TOKEN_FILE");
        let cli = Cli::try_parse_from(["harnx-review"]).unwrap();
        assert_eq!(cli.cache_idle_seconds, policy::CACHE_IDLE_SECONDS);
        assert_eq!(policy::CACHE_IDLE_SECONDS, 14 * 86_400);
        let config = cli.service_config().unwrap();
        assert_eq!(
            config.limits.cache_idle_ttl,
            Duration::from_secs(policy::CACHE_IDLE_SECONDS)
        );
        let cli = Cli::try_parse_from(["harnx-review", "--cache-idle-seconds", "60"]).unwrap();
        assert_eq!(
            cli.service_config().unwrap().limits.cache_idle_ttl,
            Duration::from_secs(60)
        );
    }

    #[cfg(unix)]
    #[test]
    fn temp_fallback_is_claimed_private_and_refused_when_unsafe() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let base = tempfile::tempdir().unwrap();
        let fresh = base.path().join("fresh");
        claim_private_dir(&fresh).unwrap();
        let mode = std::fs::metadata(&fresh).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        // Reusing our own private directory is fine.
        claim_private_dir(&fresh).unwrap();

        for bits in [0o770, 0o707, 0o777] {
            let open = base.path().join(format!("open-{bits:o}"));
            std::fs::create_dir(&open).unwrap();
            std::fs::set_permissions(&open, std::fs::Permissions::from_mode(bits)).unwrap();
            let error = claim_private_dir(&open).unwrap_err();
            assert!(error.to_string().contains("--cache-root"), "{error}");
        }

        let link = base.path().join("link");
        symlink(&fresh, &link).unwrap();
        assert!(claim_private_dir(&link).is_err());
        let file = base.path().join("file");
        std::fs::write(&file, b"x").unwrap();
        assert!(claim_private_dir(&file).is_err());
    }

    // qual:allow(unsafe) — geteuid, which has no preconditions.
    #[cfg(unix)]
    #[test]
    fn temp_fallback_owned_by_someone_else_is_refused() {
        // /  is root-owned and not group/world writable, so only the owner check rejects it
        // when the tests run as an ordinary user.
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let error = claim_private_dir(std::path::Path::new("/")).unwrap_err();
        assert!(error.to_string().contains("owned by this user"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn temp_fallback_is_per_user() {
        use std::os::unix::fs::MetadataExt;
        // A file this process creates is owned by its effective uid.
        let file = tempfile::NamedTempFile::new().unwrap();
        let uid = file.as_file().metadata().unwrap().uid();
        let dir = user_temp_dir();
        assert_eq!(dir.parent(), Some(std::env::temp_dir().as_path()));
        assert_eq!(
            dir.file_name().unwrap(),
            format!("harnx-review-{uid}").as_str()
        );
    }

    #[test]
    fn cache_root_is_the_flag_else_the_shared_user_default() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _env =
            ["HARNX_REVIEW_GITHUB_TOKEN_FILE", "HARNX_REVIEW_CACHE_ROOT"].map(EnvGuard::remove);
        let config = Cli::try_parse_from(["harnx-review"])
            .unwrap()
            .service_config()
            .unwrap();
        assert_eq!(config.cache_root, default_cache_root().unwrap());
        assert_eq!(config.cache_root.file_name().unwrap(), "harnx-review");
        let config = Cli::try_parse_from(["harnx-review", "--cache-root", "/srv/cache"])
            .unwrap()
            .service_config()
            .unwrap();
        assert_eq!(config.cache_root, PathBuf::from("/srv/cache"));
    }

    #[test]
    fn removed_cache_base_flag_is_an_unknown_argument() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _env = EnvGuard::remove("HARNX_REVIEW_GITHUB_TOKEN_FILE");
        let error = Cli::try_parse_from(["harnx-review", "--local-cache-base", "/x"]).unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
    }

    #[test]
    fn addr_requires_an_auth_config_but_not_the_other_way_round() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _env = [
            "HARNX_REVIEW_GITHUB_TOKEN_FILE",
            "HARNX_REVIEW_ADDR",
            "HARNX_REVIEW_AUTH_CONFIG",
        ]
        .map(EnvGuard::remove);
        let error = Cli::try_parse_from(["harnx-review", "--addr", "0.0.0.0:8086"]).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        let cli = Cli::try_parse_from(["harnx-review", "--auth-config", "auth.json"]).unwrap();
        assert_eq!(cli.addr, None);
        assert_eq!(oauth_addr(&cli), "127.0.0.1:8086".parse().unwrap());
        let cli = Cli::try_parse_from([
            "harnx-review",
            "--auth-config",
            "auth.json",
            "--addr",
            "0.0.0.0:9000",
        ])
        .unwrap();
        assert_eq!(oauth_addr(&cli), "0.0.0.0:9000".parse().unwrap());
        let cli = Cli::try_parse_from(["harnx-review"]).unwrap();
        assert_eq!((cli.auth_config, cli.addr), (None, None));
    }

    #[test]
    fn addr_from_the_environment_also_requires_an_auth_config() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _token = EnvGuard::remove("HARNX_REVIEW_GITHUB_TOKEN_FILE");
        let _config = EnvGuard::remove("HARNX_REVIEW_AUTH_CONFIG");
        let _addr = EnvGuard::set("HARNX_REVIEW_ADDR", "0.0.0.0:8086");
        let error = Cli::try_parse_from(["harnx-review"]).unwrap_err();
        assert_eq!(
            error.kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        let _config = EnvGuard::set("HARNX_REVIEW_AUTH_CONFIG", "auth.json");
        let cli = Cli::try_parse_from(["harnx-review"]).unwrap();
        assert_eq!(oauth_addr(&cli), "0.0.0.0:8086".parse().unwrap());
    }

    #[test]
    fn removed_mode_flags_are_unknown_arguments() {
        let _lock = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let _env = EnvGuard::remove("HARNX_REVIEW_GITHUB_TOKEN_FILE");
        // Built from the bare names so the repository search for leftover references to the
        // removed flags only finds the changelog.
        for name in ["local-mode", "harnx-tools"] {
            let flag = format!("--{name}");
            let error = Cli::try_parse_from(["harnx-review", flag.as_str()]).unwrap_err();
            assert_eq!(
                error.kind(),
                clap::error::ErrorKind::UnknownArgument,
                "{flag}"
            );
        }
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
