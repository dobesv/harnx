//! Environment-variable loading extracted from config/mod.rs for code health.
use super::*;
use std::env;

fn theme_from_terminal(enabled: bool) -> Option<String> {
    if !enabled || !*IS_STDOUT_TERMINAL {
        return None;
    }
    theme_mode(QueryOptions::default())
        .ok()
        .map(|mode| match mode {
            ThemeMode::Dark => "dark".into(),
            ThemeMode::Light => "light".into(),
        })
}

fn read_positive_u64_env(key: &str) -> Result<Option<u64>> {
    let raw = match env::var(key) {
        Ok(raw) => raw,
        Err(env::VarError::NotPresent) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let value = raw
        .trim()
        .parse::<u64>()
        .map_err(|_| anyhow::anyhow!("{key} must be a positive integer, got '{raw}'"))?;
    anyhow::ensure!(value > 0, "{key} must be a positive integer, got '{raw}'");
    Ok(Some(value))
}

impl Config {
    pub(super) fn load_envs(&mut self, detect_terminal_theme: bool) -> Result<()> {
        if let Ok(v) = env::var(get_env_name("model")) {
            self.model_id = v;
        }
        if let Some(v) = read_env_value::<f64>(&get_env_name("temperature")) {
            self.temperature = v;
        }
        if let Some(v) = read_env_value::<f64>(&get_env_name("top_p")) {
            self.top_p = v;
        }

        if let Some(Some(v)) = read_env_bool(&get_env_name("dry_run")) {
            self.dry_run = v;
        }
        if let Some(Some(v)) = read_env_bool(&get_env_name("stream")) {
            self.stream = v;
        }
        if let Some(Some(v)) = read_env_bool(&get_env_name("save")) {
            self.save = v;
        }
        if let Ok(v) = env::var(get_env_name("keybindings")) {
            if v == "vi" {
                self.keybindings = v;
            }
        }
        if let Some(v) = read_env_value::<String>(&get_env_name("editor")) {
            self.editor = v;
        }
        if let Some(v) = read_env_value::<String>(&get_env_name("wrap")) {
            self.wrap = v;
        }
        if let Some(Some(v)) = read_env_bool(&get_env_name("wrap_code")) {
            self.wrap_code = v;
        }

        if let Some(Some(v)) = read_env_bool(&get_env_name("tool_use")) {
            self.tool_use = v;
        }
        if let Ok(v) = env::var(get_env_name("toolsets")) {
            if let Ok(v) = parse_toolsets_json(&v) {
                self.toolsets = v;
            }
        }
        if let Ok(v) = env::var(get_env_name("use_tools")) {
            if v == "null" {
                self.use_tools = None;
            } else {
                self.use_tools = Some(
                    split_tool_selectors(&v)
                        .into_iter()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .collect(),
                );
            }
        }

        self.nats_lease_acquisition_timeout_secs =
            read_positive_u64_env(&get_env_name("nats_lease_acquisition_timeout_secs"))?
                .unwrap_or(self.nats_lease_acquisition_timeout_secs);
        if let Some(v) = read_env_value::<u64>(&get_env_name("cleanup_remote_sessions_days")) {
            self.cleanup_remote_sessions_days = v;
        }
        self.load_compaction_envs();
        self.load_rag_envs();

        if let Ok(v) = env::var(get_env_name("document_loaders")) {
            if let Ok(v) = serde_json::from_str(&v) {
                self.document_loaders = v;
            }
        }

        if let Some(Some(v)) = read_env_bool(&get_env_name("highlight")) {
            self.highlight = v;
        }
        if *NO_COLOR {
            self.highlight = false;
        }
        if self.highlight && self.theme.is_none() {
            if let Some(v) = read_env_value::<String>(&get_env_name("theme")) {
                self.theme = v;
            } else if let Some(theme) = theme_from_terminal(detect_terminal_theme) {
                self.theme = Some(theme);
            }
        }
        self.load_serve_envs();
        if let Some(v) = read_env_value::<String>(&get_env_name("user_agent")) {
            self.user_agent = v;
        }
        if let Some(Some(v)) = read_env_bool(&get_env_name("save_shell_history")) {
            self.save_shell_history = v;
        }
        if let Some(Some(v)) = read_env_bool(&get_env_name("terminal_status")) {
            self.terminal_status = v;
        }
        self.load_loop_detection_env();
        if let Some(v) = read_env_value::<String>(&get_env_name("sync_models_url")) {
            self.sync_models_url = v;
        }
        self.data.validate().map_err(anyhow::Error::msg)
    }

    fn load_compaction_envs(&mut self) {
        if let Some(Some(v)) = read_env_value::<usize>(&get_env_name("compress_threshold")) {
            self.compress_threshold = v;
        }
        if let Some(Some(v)) =
            read_env_value::<usize>(&get_env_name("max_compactions_without_input"))
        {
            self.max_compactions_without_input = v;
        }
    }

    fn load_rag_envs(&mut self) {
        if let Some(v) = read_env_value::<String>(&get_env_name("rag_embedding_model")) {
            self.rag_embedding_model = v;
        }
        if let Some(v) = read_env_value::<String>(&get_env_name("rag_reranker_model")) {
            self.rag_reranker_model = v;
        }
        if let Some(Some(v)) = read_env_value::<usize>(&get_env_name("rag_top_k")) {
            self.rag_top_k = v;
        }
        if let Some(v) = read_env_value::<usize>(&get_env_name("rag_chunk_size")) {
            self.rag_chunk_size = v;
        }
        if let Some(v) = read_env_value::<usize>(&get_env_name("rag_chunk_overlap")) {
            self.rag_chunk_overlap = v;
        }
        if let Some(v) = read_env_value::<String>(&get_env_name("rag_template")) {
            self.rag_template = v;
        }
    }

    /// harnx-serve's listen address, public URL, attachment origin and identity sources, plus the
    /// global `HARNX_USER_ID`, outside `load_envs` for the same reason as
    /// [`Self::load_loop_detection_env`].
    pub(super) fn load_serve_envs(&mut self) {
        if let Some(v) = read_env_value::<String>(&get_env_name("serve_addr")) {
            self.serve_addr = v;
        }
        if let Some(v) = read_env_value::<String>(&get_env_name("serve_public_url")) {
            self.serve_public_url = v;
        }
        // A blank value counts as unset, so it must not wipe a config.yaml value.
        for (name, field) in [
            (
                "serve_attachment_base",
                &mut self.data.serve_attachment_base,
            ),
            (
                "serve_attachment_addr",
                &mut self.data.serve_attachment_addr,
            ),
        ] {
            if let Some(Some(v)) = read_env_value::<String>(&get_env_name(name)) {
                if !v.trim().is_empty() {
                    *field = Some(v);
                }
            }
        }
        self.load_user_identity_envs();
    }

    /// `HARNX_LOOP_DETECTION` turns the loop guards on or off together. It
    /// lives outside `load_envs` so that function, which already branches once
    /// per setting, doesn't grow another branch.
    fn load_loop_detection_env(&mut self) {
        if let Some(Some(v)) = read_env_bool(&get_env_name("loop_detection")) {
            self.loop_detection.tool_calls = v;
            self.loop_detection.output = v;
            self.loop_detection.repeated_results = v;
        }
    }
}

/// What `load_env_file` makes of one line of the `.env` file.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EnvLine<'a> {
    /// Blank or a comment.
    Skip,
    /// `KEY=value`, both trimmed.
    Entry(&'a str, &'a str),
    /// Neither: the loader skips it without saying so.
    Invalid,
}

/// Classify one `.env` line the way `load_env_file` reads it.
pub(crate) fn classify_env_line(line: &str) -> EnvLine<'_> {
    let line = line.trim();
    if line.starts_with('#') || line.is_empty() {
        return EnvLine::Skip;
    }
    match line.split_once('=') {
        Some((key, value)) if !key.trim().is_empty() => EnvLine::Entry(key.trim(), value.trim()),
        _ => EnvLine::Invalid,
    }
}

pub fn load_env_file() -> Result<()> {
    let env_file_path = Config::env_file();
    let contents = match read_to_string(&env_file_path) {
        Ok(v) => v,
        Err(_) => return Ok(()),
    };
    debug!("Use env file '{}'", env_file_path.display());
    #[cfg(unix)]
    {
        use std::os::unix::prelude::PermissionsExt;
        let _ = std::fs::set_permissions(&env_file_path, std::fs::Permissions::from_mode(0o600));
    }
    for line in contents.lines() {
        let EnvLine::Entry(key, value) = classify_env_line(line) else {
            continue;
        };
        // Standard dotenv precedence: the ambient/inherited environment
        // always wins. The .env file only FILLS IN variables that are
        // not already set in the process environment — it never clobbers
        // an inherited value. This matches python-dotenv / node dotenv /
        // dotenvy defaults (override is opt-in, not default) and is the
        // more secure choice: operator-injected env (systemd, Docker,
        // K8s secrets) takes precedence over a user-writable file.
        // Fixes #989 (previously .env unconditionally overrode inherited
        // HARNX_LOG_* vars, which required a per-key special-case guard).
        if env::var_os(key).is_some() {
            continue;
        }
        unsafe {
            env::set_var(key, value);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_support::{env_lock, EnvGuard};

    #[test]
    fn serve_attachment_env_overrides_yaml_for_base_and_addr() {
        let _lock = env_lock();
        let _base = EnvGuard::remove("HARNX_SERVE_ATTACHMENT_BASE");
        let _addr = EnvGuard::remove("HARNX_SERVE_ATTACHMENT_ADDR");
        let mut config = Config {
            data: serde_yaml::from_str(
                "serve_attachment_base: https://yaml-files.example/\nserve_attachment_addr: 127.0.0.1:9001\n",
            )
            .unwrap(),
            ..Default::default()
        };
        config.load_serve_envs();
        assert_eq!(
            config.serve_attachment_base.as_deref(),
            Some("https://yaml-files.example/")
        );
        assert_eq!(serve_attachment_addr(&config), "127.0.0.1:9001");
        let _base = EnvGuard::new("HARNX_SERVE_ATTACHMENT_BASE", "https://env-files.example/");
        let _addr = EnvGuard::new("HARNX_SERVE_ATTACHMENT_ADDR", "127.0.0.1:9002");
        config.load_serve_envs();
        assert_eq!(
            config.serve_attachment_base.as_deref(),
            Some("https://env-files.example/")
        );
        assert_eq!(serve_attachment_addr(&config), "127.0.0.1:9002");
    }

    #[test]
    fn serve_attachment_addr_defaults_when_unset() {
        let _lock = env_lock();
        let _base = EnvGuard::remove("HARNX_SERVE_ATTACHMENT_BASE");
        let _addr = EnvGuard::remove("HARNX_SERVE_ATTACHMENT_ADDR");
        let mut config = Config::default();
        config.load_serve_envs();
        assert_eq!(config.serve_attachment_base, None);
        assert_eq!(config.serve_attachment_addr, None);
        assert_eq!(serve_attachment_addr(&config), "127.0.0.1:8001");
    }

    #[test]
    fn serve_attachment_blank_env_values_count_as_unset() {
        let _lock = env_lock();
        let _base = EnvGuard::new("HARNX_SERVE_ATTACHMENT_BASE", "  ");
        let _addr = EnvGuard::new("HARNX_SERVE_ATTACHMENT_ADDR", "  ");
        let mut config = Config::default();
        config.load_serve_envs();
        assert_eq!(config.serve_attachment_base, None);
        assert_eq!(config.serve_attachment_addr, None);
        assert_eq!(serve_attachment_addr(&config), "127.0.0.1:8001");

        let mut config = Config {
            data: serde_yaml::from_str(
                "serve_attachment_base: https://yaml-files.example/\nserve_attachment_addr: 127.0.0.1:9001\n",
            )
            .unwrap(),
            ..Default::default()
        };
        config.load_serve_envs();
        assert_eq!(
            config.serve_attachment_base.as_deref(),
            Some("https://yaml-files.example/")
        );
        assert_eq!(serve_attachment_addr(&config), "127.0.0.1:9001");
    }

    #[test]
    fn load_envs_reads_cleanup_remote_sessions_days() {
        let _lock = env_lock();
        let _cleanup_days = EnvGuard::new("HARNX_CLEANUP_REMOTE_SESSIONS_DAYS", "7");

        let mut config = Config::default();
        config.load_envs(true).unwrap();

        assert_eq!(config.cleanup_remote_sessions_days, Some(7));
    }

    #[test]
    fn load_envs_reads_max_compactions_without_input() {
        let _lock = env_lock();
        let _limit = EnvGuard::new("HARNX_MAX_COMPACTIONS_WITHOUT_INPUT", "6");

        let mut config = Config::default();
        config.load_envs(true).unwrap();

        assert_eq!(config.max_compactions_without_input, 6);
    }

    #[test]
    fn load_envs_unset_cleanup_remote_sessions_days_is_none() {
        let _lock = env_lock();
        let _cleanup_days = EnvGuard::remove("HARNX_CLEANUP_REMOTE_SESSIONS_DAYS");

        let mut config = Config::default();
        config.load_envs(true).unwrap();

        assert_eq!(config.cleanup_remote_sessions_days, None);
    }

    #[test]
    fn load_envs_reads_lease_acquisition_timeout() {
        let _lock = env_lock();
        let _timeout = EnvGuard::new("HARNX_NATS_LEASE_ACQUISITION_TIMEOUT_SECS", "23");

        let mut config = Config::default();
        config.load_envs(true).unwrap();

        assert_eq!(config.nats_lease_acquisition_timeout_secs, 23);
    }

    #[test]
    fn load_envs_rejects_zero_lease_acquisition_timeout() {
        let _lock = env_lock();
        let _timeout = EnvGuard::new("HARNX_NATS_LEASE_ACQUISITION_TIMEOUT_SECS", "0");

        let mut config = Config::default();
        let error = config.load_envs(true).unwrap_err();

        assert!(error
            .to_string()
            .contains("HARNX_NATS_LEASE_ACQUISITION_TIMEOUT_SECS must be a positive integer"));
    }

    #[test]
    fn load_envs_rejects_invalid_lease_acquisition_timeout() {
        let _lock = env_lock();
        let _timeout = EnvGuard::new("HARNX_NATS_LEASE_ACQUISITION_TIMEOUT_SECS", "abc");

        let mut config = Config::default();
        let error = config.load_envs(true).unwrap_err();

        assert!(error
            .to_string()
            .contains("HARNX_NATS_LEASE_ACQUISITION_TIMEOUT_SECS must be a positive integer"));
    }

    #[test]
    fn load_env_file_ambient_env_always_wins() {
        use std::io::Write;

        let _lock = env_lock();

        // Set inherited vars: one logging var, one arbitrary non-log var. Both
        // are already present in the ambient environment.
        let _log_level = EnvGuard::new("HARNX_LOG_LEVEL", "debug");
        let _inherited = EnvGuard::new("SOME_INHERITED_VAR", "from-ambient");
        // Ensure the .env-only var is NOT set ambiently.
        let _env_only = EnvGuard::remove("ENV_ONLY_VAR");

        // .env tries to override both inherited vars AND sets a fresh var.
        let tmpdir = tempfile::tempdir().expect("tempdir");
        let env_file = tmpdir.path().join(".env");
        let mut f = std::fs::File::create(&env_file).expect("create .env");
        f.write_all(
            b"HARNX_LOG_LEVEL=info\nSOME_INHERITED_VAR=from-dotenv\nENV_ONLY_VAR=from-dotenv\n",
        )
        .expect("write .env");
        f.sync_all().expect("sync .env");

        let _env_file = EnvGuard::new("HARNX_ENV_FILE", &env_file);

        load_env_file().expect("load_env_file");

        // Ambient env ALWAYS wins — .env must not clobber ANY already-set var,
        // not just the special-cased logging vars.
        assert_eq!(
            std::env::var("HARNX_LOG_LEVEL").ok(),
            Some("debug".to_string()),
            "inherited HARNX_LOG_LEVEL should win over .env"
        );
        assert_eq!(
            std::env::var("SOME_INHERITED_VAR").ok(),
            Some("from-ambient".to_string()),
            "any inherited (non-log) var should win over .env"
        );

        // A var absent from the ambient env IS filled in from .env.
        assert_eq!(
            std::env::var("ENV_ONLY_VAR").ok(),
            Some("from-dotenv".to_string()),
            "unset var should be filled in from .env"
        );
    }

    #[test]
    fn load_envs_terminal_status_disabled_by_zero() {
        let _lock = env_lock();
        let _terminal_status = EnvGuard::new("HARNX_TERMINAL_STATUS", "0");

        let mut config = Config::default();
        config.load_envs(true).unwrap();

        assert!(!config.terminal_status);
    }

    #[test]
    fn load_envs_terminal_status_disabled_by_false() {
        let _lock = env_lock();
        let _terminal_status = EnvGuard::new("HARNX_TERMINAL_STATUS", "false");

        let mut config = Config::default();
        config.load_envs(true).unwrap();

        assert!(!config.terminal_status);
    }

    #[test]
    fn load_envs_terminal_status_unset_defaults_to_true() {
        let _lock = env_lock();
        let _terminal_status = EnvGuard::remove("HARNX_TERMINAL_STATUS");

        let mut config = Config::default();
        config.load_envs(true).unwrap();

        assert!(config.terminal_status);
    }

    #[test]
    fn load_envs_terminal_status_enabled_by_one() {
        let _lock = env_lock();
        let _terminal_status = EnvGuard::new("HARNX_TERMINAL_STATUS", "1");

        let mut config = Config::default();
        config.load_envs(true).unwrap();

        assert!(config.terminal_status);
    }

    #[test]
    fn load_envs_loop_detection_disabled_by_zero() {
        let _lock = env_lock();
        let _guard = EnvGuard::new("HARNX_LOOP_DETECTION", "0");

        let mut config = Config::default();
        config.load_envs(true).unwrap();

        assert!(!config.loop_detection.tool_calls);
        assert!(!config.loop_detection.output);
        assert!(!config.loop_detection.repeated_results);
    }

    #[test]
    fn load_envs_loop_detection_unset_defaults_to_on() {
        let _lock = env_lock();
        let _guard = EnvGuard::remove("HARNX_LOOP_DETECTION");

        let mut config = Config::default();
        config.load_envs(true).unwrap();

        assert!(config.loop_detection.tool_calls);
        assert!(config.loop_detection.output);
        assert!(config.loop_detection.repeated_results);
    }
}
