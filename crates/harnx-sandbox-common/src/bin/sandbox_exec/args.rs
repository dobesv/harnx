// SPDX-License-Identifier: MIT OR Apache-2.0

use harnx_sandbox_common::IN_SANDBOX_ENV;
use std::{
    env,
    ffi::{OsStr, OsString},
    path::PathBuf,
};

#[cfg(unix)]
#[derive(Default)]
pub(super) struct SandboxConfig {
    pub(super) exec_paths: Vec<PathBuf>,
    pub(super) write_paths: Vec<PathBuf>,
    pub(super) read_paths: Vec<PathBuf>,
    pub(super) env_vars: Vec<(String, String)>,
    pub(super) no_network: bool,
    pub(super) working_dir: Option<PathBuf>,
    pub(super) command: Vec<OsString>,
}

#[cfg(unix)]
pub(super) fn print_usage() {
    println!(
        "harnx-sandbox-exec [OPTIONS] -- <command> [args...]\n\nOptions:\n  --write <path>       Allow read+write (repeatable)\n  --read <path>        Allow read-only (repeatable)\n  --exec <path>        Allow read+execute (repeatable)\n  --env VAR[=VALUE]    Pass VAR from host env or set VALUE explicitly (repeatable)\n  --env-stdin         Read child env JSON from private stdin, then close it\n  --no-network         Disable networking (default: networking allowed)\n  --working-dir <path> Set working directory of spawned command\n  --help, -h           Print this help"
    );
}

#[cfg(unix)]
fn parse_path_arg<I>(args: &mut I, flag: &str) -> Result<PathBuf, String>
where
    I: Iterator<Item = OsString>,
{
    args.next()
        .map(PathBuf::from)
        .ok_or_else(|| format!("sandbox-exec: missing value for {flag}"))
}

#[cfg(unix)]
fn parse_env_arg(raw: &OsStr) -> Result<(String, Option<String>), String> {
    let s = raw
        .to_str()
        .ok_or_else(|| "sandbox-exec: --env value is not valid UTF-8".to_string())?;
    if s.is_empty() {
        return Err("sandbox-exec: --env requires a non-empty variable name".to_string());
    }
    match s.split_once('=') {
        Some((key, value)) => {
            if key.is_empty() {
                return Err("sandbox-exec: --env requires a non-empty variable name".to_string());
            }
            Ok((key.to_string(), Some(value.to_string())))
        }
        None => Ok((s.to_string(), None)),
    }
}

#[cfg(unix)]
fn merged_environment(
    cli_env: Vec<(String, String)>,
    env_stdin: bool,
) -> Result<Vec<(String, String)>, String> {
    let mut env: std::collections::BTreeMap<_, _> = cli_env.into_iter().collect();
    if env_stdin {
        env.extend(read_stdin_env()?);
    }
    env.insert(IN_SANDBOX_ENV.to_string(), "1".to_string());
    Ok(env.into_iter().collect())
}

#[cfg(unix)]
fn parse_env_option(
    args: &mut impl Iterator<Item = OsString>,
) -> Result<Option<(String, String)>, String> {
    let raw = args
        .next()
        .ok_or_else(|| "sandbox-exec: missing value for --env".to_string())?;
    let (key, value) = parse_env_arg(&raw)?;
    Ok(value
        .or_else(|| env::var(&key).ok())
        .map(|value| (key, value)))
}

/// Consume the private payload, then remove the descriptor before any fork.
/// EOF alone isn't enough: a child could rewind an inherited anonymous file.
#[cfg(unix)]
fn read_stdin_env() -> Result<Vec<(String, String)>, String> {
    let env = harnx_sandbox_common::child_env::read(std::io::stdin().lock())
        .map_err(|error| format!("sandbox-exec: {error}"))?;
    let null = std::fs::File::open("/dev/null").map_err(|error| error.to_string())?;
    rustix::stdio::dup2_stdin(&null)
        .map_err(|_| "sandbox-exec: failed to close environment transport".to_string())?;
    Ok(env)
}

#[cfg(unix)]
pub(super) fn parse_args() -> Result<Option<SandboxConfig>, String> {
    let mut args = env::args_os().skip(1);
    let mut config = SandboxConfig::default();
    let mut env_stdin = false;

    while let Some(arg) = args.next() {
        if arg == OsStr::new("--") {
            config.command = args.collect();
            if config.command.is_empty() {
                return Err("sandbox-exec: missing command after --".to_string());
            }
            config.env_vars = merged_environment(config.env_vars, env_stdin)?;
            return Ok(Some(config));
        }

        match arg.as_os_str() {
            flag if flag == OsStr::new("--write") => {
                config
                    .write_paths
                    .push(parse_path_arg(&mut args, "--write")?);
            }
            flag if flag == OsStr::new("--read") => {
                config.read_paths.push(parse_path_arg(&mut args, "--read")?);
            }
            flag if flag == OsStr::new("--exec") => {
                config.exec_paths.push(parse_path_arg(&mut args, "--exec")?);
            }
            flag if flag == OsStr::new("--env") => {
                config.env_vars.extend(parse_env_option(&mut args)?);
            }
            flag if flag == OsStr::new("--env-stdin") => {
                if env_stdin {
                    return Err("sandbox-exec: duplicate --env-stdin".to_string());
                }
                env_stdin = true;
            }
            flag if flag == OsStr::new("--working-dir") => {
                config.working_dir = Some(parse_path_arg(&mut args, "--working-dir")?);
            }
            flag if flag == OsStr::new("--no-network") => {
                config.no_network = true;
            }
            flag if flag == OsStr::new("--help") || flag == OsStr::new("-h") => {
                return Ok(None);
            }
            _ => {
                return Err(format!(
                    "sandbox-exec: unexpected argument: {}",
                    arg.to_string_lossy()
                ));
            }
        }
    }

    Err("sandbox-exec: missing -- before command".to_string())
}
