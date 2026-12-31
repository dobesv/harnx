// SPDX-License-Identifier: MIT OR Apache-2.0

use harnx_slack_gateway::cli::Settings;
use std::path::Path;
use tempfile::TempDir;

/// A private harnx configuration directory. The process uses it from then on.
pub struct ConfigDir(TempDir);

impl ConfigDir {
    pub fn new() -> Self {
        harnx_core::require_nextest();
        let dir = tempfile::tempdir().unwrap();
        std::env::set_var("HARNX_CONFIG_DIR", dir.path());
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        self.0.path()
    }

    pub fn write(&self, path: impl AsRef<Path>, content: &str) {
        let path = self.0.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    pub fn write_cluster(&self, name: &str, url: &str) {
        self.write(
            format!("nats_servers/{name}.yaml"),
            &format!("url: {url}\n"),
        );
    }
}

/// Settings for the agent `helper` on the cluster `shared`, and a Slack that nobody can reach.
pub fn settings() -> Settings {
    Settings {
        bot_token: "xoxb-test".into(),
        app_token: "xapp-test".into(),
        cluster: "shared".into(),
        default_agent: "helper".into(),
        web_url: None,
        access_rules: None,
        open_access: false,
        max_threads: 50,
        connections: 2,
        slack_api_url: Some("http://127.0.0.1:9/api".parse().unwrap()),
    }
}
