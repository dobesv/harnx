// SPDX-License-Identifier: MIT OR Apache-2.0

use super::enabled_sandbox_config;
use crate::server::{command::trusted_helper_path, BashServer};
use std::path::Path;

#[test]
fn default_helper_identity_is_a_fixed_executable_sibling_not_a_path_search() {
    let configured = Path::new("harnx-sandbox-exec");
    let helper = trusted_helper_path(configured).unwrap();
    let executable = std::env::current_exe().unwrap();
    assert_eq!(helper, executable.parent().unwrap().join(configured));
    assert!(helper.is_absolute());
    let relative = trusted_helper_path(Path::new("./operator/helper")).unwrap();
    assert!(relative.is_absolute());
    assert!(relative.ends_with("operator/helper"));
}

#[test]
fn configured_helper_is_pinned_before_calls_change_working_directory() {
    let mut config = enabled_sandbox_config();
    config.sandbox_run_path = "./operator/helper".into();
    let server = BashServer::new_with_sandbox(config);
    assert!(server.inner.sandbox_config.sandbox_run_path.is_absolute());
    assert!(server
        .inner
        .sandbox_config
        .sandbox_run_path
        .ends_with("operator/helper"));
}

#[test]
fn relative_template_grants_and_execution_logs_are_anchored_at_registration() {
    let template = serde_yaml::from_str("name: relative\nsandbox: {read: [relative/read], write: [relative/write]}\nscript: 'true'\n").unwrap();
    let server = BashServer::new_with_templates(enabled_sandbox_config(), vec![template]).unwrap();
    let registered = &server.inner.templates["relative"];
    assert_eq!(
        registered.read_paths,
        [std::path::absolute("relative/read").unwrap()]
    );
    assert_eq!(
        registered.write_paths,
        [std::path::absolute("relative/write").unwrap()]
    );
    assert!(server.inner.log_dir.is_absolute());
}
