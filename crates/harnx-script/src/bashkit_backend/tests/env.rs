use super::*;
use crate::ScriptEnv;

/// Text that shell quoting would mangle: quotes of both kinds, expansions,
/// a backslash, globs and a newline.
const AWKWARD: &str = "Review \"retry\" and 'Config::init'\n`date` $HOME ${x:-y} \\n *.rs";

async fn run_with_env(script: &str, env: ScriptEnv) -> ScriptRun {
    BashKitBackend
        .run(crate::ScriptRequest {
            env,
            script,
            python_functions: None,
            limits: ScriptLimits::default(),
            commands: vec![],
            fs_mounts: vec![],
            cancel: CancellationToken::new(),
        })
        .await
}

fn awkward_env() -> ScriptEnv {
    ScriptEnv::new([
        ("PROMPT".to_string(), AWKWARD.to_string()),
        ("empty".to_string(), String::new()),
    ])
    .unwrap()
}

#[tokio::test]
async fn bash_expands_env_values_unchanged() {
    let result = run_with_env(
        r#"printf '%s' "$PROMPT" > /tmp/p; printf '%s|' "${empty-unset}"; wc -c < /tmp/p"#,
        awkward_env(),
    )
    .await;
    assert_eq!(result.status, ScriptStatus::Ok, "{result:?}");
    assert_eq!(result.stdout, format!("|{}\n", AWKWARD.len()), "{result:?}");
    let result = run_with_env(r#"printf '%s' "$PROMPT""#, awkward_env()).await;
    assert_eq!(result.stdout, AWKWARD, "{result:?}");
}

#[tokio::test]
async fn python_reads_env_values_unchanged() {
    let result = run_with_env(
        r#"python3 -c 'import os; print(os.getenv("PROMPT") == os.getenv("PROMPT", ""), len(os.getenv("PROMPT")), repr(os.getenv("empty")))'"#,
        awkward_env(),
    )
    .await;
    assert_eq!(result.status, ScriptStatus::Ok, "{result:?}");
    assert_eq!(
        result.stdout,
        format!("True {} ''\n", AWKWARD.chars().count()),
        "{result:?}"
    );
}

#[tokio::test]
async fn variables_start_unset_without_env() {
    let result = run_with_env(r#"echo "${PROMPT-unset}""#, ScriptEnv::default()).await;
    assert_eq!(result.stdout, "unset\n", "{result:?}");
}
