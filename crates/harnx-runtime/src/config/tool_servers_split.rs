//! Tool server config for NATS-based tool servers.
//!
//! These configs specify which NATS tool servers to spawn as separate processes.
//! Each entry defines a subprocess that registers its tools over NATS.

use super::*;
use anyhow::Context as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::collections::HashMap;
use std::time::Duration;

/// Default value for boolean fields that should default to `true`.
fn default_true() -> bool {
    true
}

/// How long an idle tool server keeps running after its last user goes away.
///
/// YAML spelling: a whole number of seconds (`linger: 300`) or the word
/// `never` (`linger: never`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolServerLinger {
    /// Stop the server this long after its last user is released.
    After(Duration),
    /// Never stop the server for idleness; only worker shutdown stops it.
    Never,
}

impl Serialize for ToolServerLinger {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            // The YAML form is whole seconds only. Refuse a sub-second value
            // instead of truncating it to a shorter linger.
            Self::After(duration) if duration.subsec_nanos() != 0 => {
                Err(serde::ser::Error::custom(format!(
                    "linger must be a whole number of seconds, got {duration:?}"
                )))
            }
            Self::After(duration) => serializer.serialize_u64(duration.as_secs()),
            Self::Never => serializer.serialize_str("never"),
        }
    }
}

impl<'de> Deserialize<'de> for ToolServerLinger {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl serde::de::Visitor<'_> for Visitor {
            type Value = ToolServerLinger;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a whole number of seconds or the word `never`")
            }

            fn visit_u64<E: serde::de::Error>(self, seconds: u64) -> Result<Self::Value, E> {
                Ok(ToolServerLinger::After(Duration::from_secs(seconds)))
            }

            fn visit_i64<E: serde::de::Error>(self, seconds: i64) -> Result<Self::Value, E> {
                u64::try_from(seconds)
                    .map(|seconds| ToolServerLinger::After(Duration::from_secs(seconds)))
                    .map_err(|_| E::invalid_value(serde::de::Unexpected::Signed(seconds), &self))
            }

            fn visit_str<E: serde::de::Error>(self, word: &str) -> Result<Self::Value, E> {
                match word {
                    "never" => Ok(ToolServerLinger::Never),
                    _ => Err(E::invalid_value(serde::de::Unexpected::Str(word), &self)),
                }
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

/// Configuration for a NATS-based tool server spawned as a subprocess.
///
/// Each tool server is a separate process that connects to the shared NATS
/// broker and advertises its tools via the KV registry. The runtime spawns
/// these servers on demand when a session needs their tools.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct ToolServerConfig {
    /// Server name, set from the config file stem by the loader.
    #[serde(default)]
    pub name: String,

    /// Command to execute (binary name or path).
    pub command: String,

    /// Arguments to pass to the command.
    #[serde(default)]
    pub args: Vec<String>,

    /// Environment variables to set for the server process.
    #[serde(default)]
    pub env: HashMap<String, String>,

    /// Whether this server should be spawned. Defaults to `true`.
    #[serde(default = "default_true")]
    pub enabled: bool,

    /// Human-readable description of the server.
    #[serde(default)]
    pub description: Option<String>,

    /// How long this server keeps running after its last user is released.
    ///
    /// Unset uses the worker-wide `tool_server_linger` (60 s by default). A
    /// number of seconds overrides it for this server; `never` keeps the
    /// server running until the worker shuts down.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub linger: Option<ToolServerLinger>,

    /// Package this server belongs to, set at runtime by the package loader.
    ///
    /// `None` for user-provided configs; `Some(package_name)` for servers
    /// installed from packages.
    #[serde(skip)]
    pub package: Option<String>,

    /// Per-tool-server hooks configuration.
    ///
    /// Hooks defined here apply only to tools provided by this tool server.
    /// Merged with global and agent hooks at runtime.
    #[serde(default)]
    pub hooks: Option<HooksConfig>,

    /// Ordered middleware declarations, independent of tool-server process management.
    #[serde(
        default,
        skip_serializing_if = "harnx_core::middleware::MiddlewareConfig::is_empty"
    )]
    pub middleware: harnx_core::middleware::MiddlewareConfig,
}

impl ToolServerConfig {
    /// How long this server keeps running once idle: its own `linger` if set,
    /// else `default` (the worker-wide `tool_server_linger`). `None` means
    /// never stop it for idleness.
    pub fn idle_linger(&self, default: Duration) -> Option<Duration> {
        match self.linger {
            None => Some(default),
            Some(ToolServerLinger::After(duration)) => Some(duration),
            Some(ToolServerLinger::Never) => None,
        }
    }
}

impl Config {
    /// Load tool server configs from a directory of YAML files.
    ///
    /// Each `.yaml` file in `dir` defines one tool server. The file stem
    /// (basename without extension) becomes the server's `name`.
    pub fn load_tool_servers_from_dir(dir: &Path) -> Result<Vec<ToolServerConfig>> {
        Self::load_tool_servers_with_middleware_base(dir, None)
    }

    pub(super) fn load_tool_servers_with_middleware_base(
        dir: &Path,
        package_dir: Option<&Path>,
    ) -> Result<Vec<ToolServerConfig>> {
        let files = dir
            .exists()
            .then(|| Self::sorted_yaml_files(dir))
            .transpose()?
            .unwrap_or_default();
        files
            .iter()
            .filter_map(|path| Self::load_tool_server_file(path, package_dir).transpose())
            .collect()
    }

    fn load_tool_server_file(
        path: &Path,
        package_dir: Option<&Path>,
    ) -> Result<Option<ToolServerConfig>> {
        let Some(stem) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.is_empty())
        else {
            return Ok(None);
        };
        let content = read_to_string(path)
            .with_context(|| format!("Failed to read tool server config '{}'", path.display()))?;
        let mut server: ToolServerConfig = serde_yaml::from_str(&content)
            .with_context(|| format!("Failed to parse tool server config '{}'", path.display()))?;
        server.name = stem.to_owned();
        middleware::bind_middleware(
            &mut server.middleware,
            middleware::file_origin(path, package_dir)?,
        )?;
        if let Some(hooks) = &mut server.hooks {
            event_hooks::bind_event_hooks(hooks, middleware::file_origin(path, package_dir)?)?;
        }
        Ok(Some(server))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_support::{env_lock, EnvGuard};
    use std::fs;

    #[test]
    fn deserializes_minimal_config_with_defaults() {
        let yaml = r#"
command: harnx-time-tools
"#;
        let config: ToolServerConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.name, "");
        assert_eq!(config.command, "harnx-time-tools");
        assert!(config.args.is_empty());
        assert!(config.env.is_empty());
        assert!(config.enabled);
        assert!(config.description.is_none());
        assert!(config.package.is_none());
        assert!(config.hooks.is_none());
        assert!(config.linger.is_none());
    }

    #[test]
    fn deserializes_linger_seconds_and_never() {
        let seconds: ToolServerConfig = serde_yaml::from_str("command: x\nlinger: 300\n").unwrap();
        assert_eq!(
            seconds.linger,
            Some(ToolServerLinger::After(Duration::from_secs(300)))
        );
        let never: ToolServerConfig = serde_yaml::from_str("command: x\nlinger: never\n").unwrap();
        assert_eq!(never.linger, Some(ToolServerLinger::Never));
        let zero: ToolServerConfig = serde_yaml::from_str("command: x\nlinger: 0\n").unwrap();
        assert_eq!(zero.linger, Some(ToolServerLinger::After(Duration::ZERO)));
    }

    #[test]
    fn rejects_invalid_linger() {
        for bad in ["-1", "forever", "1.5", "[]"] {
            let yaml = format!("command: x\nlinger: {bad}\n");
            assert!(
                serde_yaml::from_str::<ToolServerConfig>(&yaml).is_err(),
                "linger: {bad} should be rejected"
            );
        }
    }

    #[test]
    fn linger_round_trips_through_yaml() {
        for linger in [
            ToolServerLinger::Never,
            ToolServerLinger::After(Duration::from_secs(90)),
        ] {
            let yaml = serde_yaml::to_string(&linger).unwrap();
            assert_eq!(
                serde_yaml::from_str::<ToolServerLinger>(&yaml).unwrap(),
                linger
            );
        }
    }

    #[test]
    fn idle_linger_prefers_the_server_setting_over_the_default() {
        let default = Duration::from_secs(60);
        let with = |linger| ToolServerConfig {
            linger,
            ..serde_yaml::from_str("command: x\n").unwrap()
        };
        assert_eq!(with(None).idle_linger(default), Some(default));
        let five = Duration::from_secs(5);
        assert_eq!(
            with(Some(ToolServerLinger::After(five))).idle_linger(default),
            Some(five)
        );
        assert_eq!(
            with(Some(ToolServerLinger::Never)).idle_linger(default),
            None
        );
    }

    #[test]
    fn serializing_sub_second_linger_fails_instead_of_truncating() {
        let linger = ToolServerLinger::After(Duration::from_millis(1500));
        let error = serde_yaml::to_string(&linger).unwrap_err().to_string();
        assert!(error.contains("whole number of seconds"), "{error}");
    }

    #[test]
    fn deserializes_config_with_hooks() {
        let yaml = r#"
command: harnx-time-tools
hooks:
  max_resume: 3
  Stop:
    - name: audit
      bash: 'event_input | add_context "stopped"'
"#;
        let config: ToolServerConfig = serde_yaml::from_str(yaml).unwrap();
        assert_eq!(config.command, "harnx-time-tools");
        let hooks = config.hooks.as_ref().expect("hooks should be parsed");
        assert_eq!(hooks.max_resume, Some(3));
        let chain = hooks.list(harnx_core::hooks::HookEventKind::Stop);
        assert_eq!(chain.entries.len(), 1);
        assert_eq!(chain.entries[0].name(), "audit");
    }

    #[test]
    fn shipped_bash_configs_match_and_declare_their_middleware() {
        let coding = include_str!("../../../../packages/coding/tool_servers/bash.yaml");
        let pantheon = include_str!("../../../../packages/pantheon/tool_servers/bash.yaml");
        assert_eq!(coding, pantheon);

        let config: ToolServerConfig = serde_yaml::from_str(coding).expect("parse bash config");
        assert!(config.hooks.is_none());
        let middleware = serde_json::to_value(&config.middleware).unwrap();
        let entries = middleware.as_array().expect("middleware entries");
        let names: Vec<_> = entries.iter().map(|entry| &entry["name"]).collect();
        assert_eq!(names, ["proxy-auth", "github-attribution"]);
        let entry = |name: &str| {
            entries
                .iter()
                .find(|entry| entry["name"] == name)
                .unwrap_or_else(|| panic!("missing {name} middleware"))
        };

        let proxy_auth = entry("proxy-auth");
        assert_eq!(proxy_auth["match"], "^bash_(exec|spawn)$");
        assert_eq!(
            proxy_auth["tools"],
            serde_json::json!(["proxy_auth_environment"])
        );
        assert_eq!(proxy_auth["script"], "middleware/proxy-auth.py");

        let attribution = entry("github-attribution");
        assert_eq!(
            attribution["match"],
            "^(?:pantheon__)?bash_gh_(issue_comment|pr_comment|pr_reply)$"
        );
        assert_eq!(attribution["script"], "middleware/github-attribution.py");
        assert!(attribution
            .get("tools")
            .is_none_or(|tools| tools.is_null() || tools.as_array().is_some_and(Vec::is_empty)));
    }

    #[test]
    fn loads_from_user_config_dir() {
        let _guard = env_lock();
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let config_dir = temp_dir.path();

        // Write a tool_servers/time.yaml
        let tool_servers_dir = config_dir.join(paths::TOOL_SERVERS_DIR_NAME);
        fs::create_dir_all(&tool_servers_dir).expect("create tool_servers dir");
        fs::write(
            tool_servers_dir.join("time.yaml"),
            "command: harnx-time-tools\n",
        )
        .expect("write time.yaml");

        // Set HARNX_CONFIG_DIR to temp dir
        let _env_guard = EnvGuard::new("HARNX_CONFIG_DIR", config_dir);

        // Load config via load_from_file (which calls loader_split logic)
        let config_file = config_dir.join(paths::CONFIG_FILE_NAME);
        fs::write(&config_file, "model: openai\n").expect("write config.yaml");

        let config = Config::load_from_file(&config_file).expect("load config");

        // Verify tool_servers loaded with name = "time"
        assert_eq!(config.tool_servers.len(), 1);
        assert_eq!(config.tool_servers[0].name, "time");
        assert_eq!(config.tool_servers[0].command, "harnx-time-tools");
        assert!(config.tool_servers[0].package.is_none());
    }

    #[test]
    fn loads_tool_servers_from_package_dir() {
        let _guard = env_lock();
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let config_dir = temp_dir.path();
        let package_tool_servers = config_dir
            .join(paths::PACKAGES_DIR_NAME)
            .join("coding")
            .join(paths::TOOL_SERVERS_DIR_NAME);
        fs::create_dir_all(&package_tool_servers).expect("create package tool_servers dir");
        fs::write(
            package_tool_servers.join("time.yaml"),
            "command: harnx-time-tools\n",
        )
        .expect("write package time.yaml");
        let _env_guard = EnvGuard::new("HARNX_CONFIG_DIR", config_dir);
        let config_file = config_dir.join(paths::CONFIG_FILE_NAME);
        fs::write(&config_file, "model: openai\n").expect("write config.yaml");

        let config = Config::load_from_file(&config_file).expect("load config");

        assert_eq!(config.tool_servers.len(), 1);
        assert_eq!(config.tool_servers[0].name, "time");
        assert_eq!(config.tool_servers[0].package.as_deref(), Some("coding"));
    }

    #[test]
    fn loads_package_tool_servers_in_name_order() {
        let _guard = env_lock();
        let temp_dir = tempfile::tempdir().expect("temp dir");
        let config_dir = temp_dir.path();
        for (package, command) in [("zzz", "from-zzz"), ("aaa", "from-aaa")] {
            let server_dir = config_dir
                .join(paths::PACKAGES_DIR_NAME)
                .join(package)
                .join(paths::TOOL_SERVERS_DIR_NAME);
            fs::create_dir_all(&server_dir).expect("create package tool_servers dir");
            fs::write(server_dir.join("dup.yaml"), format!("command: {command}\n"))
                .expect("write duplicate tool server");
        }
        let _env_guard = EnvGuard::new("HARNX_CONFIG_DIR", config_dir);
        let config_file = config_dir.join(paths::CONFIG_FILE_NAME);
        fs::write(&config_file, "model: openai\n").expect("write config.yaml");

        let config = Config::load_from_file(&config_file).expect("load config");

        assert_eq!(config.tool_servers.len(), 2);
        assert_eq!(config.tool_servers[0].package.as_deref(), Some("aaa"));
        assert_eq!(config.tool_servers[0].command, "from-aaa");
        assert_eq!(config.tool_servers[1].package.as_deref(), Some("zzz"));
    }
}
