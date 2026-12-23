//! Errors for agent names that match no agent file.
#![cfg(test)]

use super::*;
use crate::config::test_support::{env_lock_async, EnvGuard};
use crate::utils::create_abort_signal;

#[tokio::test]
async fn loading_a_missing_agent_says_it_was_not_found() {
    let _lock = env_lock_async().await;
    let temp = tempfile::tempdir().unwrap();
    let _config_dir = EnvGuard::new("HARNX_CONFIG_DIR", temp.path());
    let config = GlobalConfig::default();

    for name in ["sispyhus", "pantheon/sispyhus"] {
        let expected = format!("agent '{name}' not found");
        let retrieved = config.read().retrieve_agent(name).unwrap_err();
        assert_eq!(format!("{retrieved:#}"), expected);
        let activated = init(&config, name, create_abort_signal())
            .await
            .unwrap_err();
        assert_eq!(format!("{activated:#}"), expected);
    }
}
