use super::{child_runtime_env, SHOWN_ENV};

/// The summary for exactly `vars`, whatever the test run itself inherited.
/// Changes this process's environment, which nextest gives each test alone.
fn summary_with(vars: &[(&str, &str)]) -> String {
    harnx_core::require_nextest();
    for name in SHOWN_ENV {
        std::env::remove_var(name);
    }
    for (name, value) in vars {
        std::env::set_var(name, value);
    }
    child_runtime_env()
}

#[test]
fn proxy_and_registry_credentials_stay_out_of_the_summary() {
    let summary = summary_with(&[
        ("HTTP_PROXY", "http://user:hunter2@proxy.test:3128"),
        ("HTTPS_PROXY", "user:hunter2@secure.test:3129"),
        ("npm_config_proxy", "http://user:hunter2/@x#y@npm.test:3130"),
        ("npm_config_registry", "https://hunter2@registry.test/npm/"),
    ]);

    assert!(!summary.contains("hunter2"), "{summary}");
    assert!(!summary.contains("user"), "{summary}");
    for shown in [
        "HTTP_PROXY=http://***@proxy.test:3128",
        "HTTPS_PROXY=***@secure.test:3129",
        "npm_config_proxy=http://***@npm.test:3130",
        "npm_config_registry=https://***@registry.test/npm/",
    ] {
        assert!(summary.contains(shown), "missing {shown}: {summary}");
    }
}

#[test]
fn values_without_credentials_are_shown_in_full() {
    let vars = [
        ("HTTP_PROXY", "http://proxy.test:3128"),
        ("HTTPS_PROXY", "secure.test:3129"),
        ("NO_PROXY", "localhost,.internal.test"),
        ("NODE_EXTRA_CA_CERTS", "/opt/openssl@3/cert.pem"),
        ("npm_config_registry", "https://registry.test/npm/"),
    ];
    let summary = summary_with(&vars);

    for (name, value) in vars {
        let shown = format!("{name}={value}");
        assert!(summary.contains(&shown), "missing {shown}: {summary}");
    }
}
