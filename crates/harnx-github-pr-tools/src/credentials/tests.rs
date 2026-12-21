// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;
use std::{cell::Cell, collections::HashMap};

fn select(
    vars: &[(&str, &str)],
    gh: Option<&str>,
) -> (
    Result<Option<SelectedBackend>, CredentialConfigError>,
    usize,
) {
    let vars: HashMap<String, String> = vars
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    let calls = Cell::new(0);
    let env = |name: &str| vars.get(name).cloned();
    let gh_cli = || {
        calls.set(calls.get() + 1);
        gh.map(str::to_owned)
    };
    let selected = select_backend(&env, &gh_cli);
    (selected, calls.get())
}

fn token_of(selected: &SelectedBackend) -> String {
    match &selected.backend {
        Backend::Pat(Some(secret)) => secret.expose().to_owned(),
        other => panic!("expected a token backend, got {other:?}"),
    }
}

#[test]
fn app_wins_over_tokens() {
    let (selected, gh_calls) = select(
        &[
            (ENV_APP_ID, "12"),
            (ENV_APP_PRIVATE_KEY, "/keys/app.pem"),
            (ENV_GH_TOKEN, "ghp_a"),
        ],
        Some("gho_cli"),
    );
    let selected = selected.unwrap().unwrap();
    assert_eq!(selected.source, CredentialSource::App);
    match selected.backend {
        Backend::App {
            app_id,
            installation_id,
            private_key_file,
        } => {
            assert_eq!(app_id, "12");
            assert_eq!(installation_id, None);
            assert_eq!(private_key_file, PathBuf::from("/keys/app.pem"));
        }
        other => panic!("expected App, got {other:?}"),
    }
    assert_eq!(gh_calls, 0);
}

#[test]
fn app_installation_id_is_optional_but_validated() {
    let (selected, _) = select(
        &[
            (ENV_APP_ID, "12"),
            (ENV_APP_PRIVATE_KEY, "/k.pem"),
            (ENV_APP_INSTALLATION_ID, "77"),
        ],
        None,
    );
    assert!(matches!(
        selected.unwrap().unwrap().backend,
        Backend::App {
            installation_id: Some(77),
            ..
        }
    ));
    let (selected, _) = select(
        &[
            (ENV_APP_ID, "12"),
            (ENV_APP_PRIVATE_KEY, "/k.pem"),
            (ENV_APP_INSTALLATION_ID, "zero"),
        ],
        None,
    );
    assert_eq!(selected.unwrap_err(), CredentialConfigError::InstallationId);
}

#[test]
fn app_needs_both_id_and_key() {
    let (selected, _) = select(&[(ENV_APP_ID, "12"), (ENV_GITHUB_TOKEN, "ghp_b")], None);
    let selected = selected.unwrap().unwrap();
    assert_eq!(selected.source, CredentialSource::GithubToken);
}

#[test]
fn gh_token_then_github_token_then_cli() {
    let (selected, gh_calls) = select(
        &[(ENV_GH_TOKEN, "ghp_a"), (ENV_GITHUB_TOKEN, "ghp_b")],
        Some("gho_cli"),
    );
    let selected = selected.unwrap().unwrap();
    assert_eq!(
        (selected.source, token_of(&selected)),
        (CredentialSource::GhToken, "ghp_a".into())
    );
    assert_eq!(gh_calls, 0);

    let (selected, gh_calls) = select(&[(ENV_GITHUB_TOKEN, "ghp_b")], Some("gho_cli"));
    let selected = selected.unwrap().unwrap();
    assert_eq!(
        (selected.source, token_of(&selected)),
        (CredentialSource::GithubToken, "ghp_b".into())
    );
    assert_eq!(gh_calls, 0);

    let (selected, gh_calls) = select(&[], Some("gho_cli\n"));
    let selected = selected.unwrap().unwrap();
    assert_eq!(
        (selected.source, token_of(&selected)),
        (CredentialSource::GhCli, "gho_cli".into())
    );
    assert_eq!(gh_calls, 1);
}

#[test]
fn nothing_configured_selects_nothing() {
    let (selected, gh_calls) = select(&[], None);
    assert!(selected.unwrap().is_none());
    assert_eq!(gh_calls, 1);
}

#[test]
fn an_unusable_token_falls_through_to_the_next_source() {
    let (selected, _) = select(
        &[(ENV_GH_TOKEN, "bad token"), (ENV_GITHUB_TOKEN, "ok")],
        None,
    );
    assert_eq!(
        selected.unwrap().unwrap().source,
        CredentialSource::GithubToken
    );
}

#[test]
fn process_env_reads_set_variables_and_skips_missing_ones() {
    assert!(process_env("PATH").is_some());
    assert_eq!(
        process_env("HARNX_GITHUB_PR_TOOLS_SURELY_UNSET_VARIABLE"),
        None
    );
}
