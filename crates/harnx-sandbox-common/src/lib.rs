pub mod args;
#[cfg(unix)]
pub mod child_env;
pub mod config;
#[cfg(unix)]
pub mod defaults;
#[cfg(unix)]
pub mod home_guard {
    pub use harnx_tool_allow::{is_home_or_ancestor, resolve_path};
}
#[cfg(target_os = "macos")]
pub mod macos_sandbox;
pub mod path_expand {
    pub use harnx_tool_allow::{expand_path_var, expand_tilde};
}
#[cfg(unix)]
pub mod root_detection {
    pub use harnx_tool_allow::{detect_project_root, RootKind};
}

pub use args::build_default_sandbox_args;
pub use config::SandboxConfig;

/// Set to `1` in the environment of every command `harnx-sandbox-exec` runs.
/// Nothing inside the sandbox can create namespaces (on Linux birdcage's
/// seccomp filter rejects them), so a command that would nest a sandbox, such
/// as the test runner `scripts/nextest-sandbox`, checks this to pick something
/// that works there.
pub const IN_SANDBOX_ENV: &str = "HARNX_IN_SANDBOX";

/// XDG Base Directory Specification variables that are safe to pass through
/// to sandboxed processes. Deny-by-default whitelist: only these XDG vars are
/// forwarded. Notably EXCLUDES `XDG_RUNTIME_DIR` (locates the DBus session bus
/// / keyring — a credential-leak vector) and all desktop-session/seat vars
/// (`XDG_SESSION_*`, `XDG_SEAT*`, `XDG_VTNR`, `XDG_CURRENT_DESKTOP`, etc.),
/// which sandboxed CLI tools do not need.
pub const SAFE_XDG_VARS: &[&str] = &[
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
    "XDG_BIN_HOME",
    "XDG_DATA_DIRS",
    "XDG_CONFIG_DIRS",
];

#[cfg(unix)]
pub use defaults::{
    push_env_relative_defaults, push_home_relative_defaults, system_writable_paths,
    HOME_EXEC_PATHS, HOME_READ_PATHS, HOME_RWX_PATHS, HOME_WRITE_PATHS, SYSTEM_EXEC_PATHS,
    SYSTEM_READ_PATHS,
};
#[cfg(unix)]
pub use home_guard::{is_home_or_ancestor, resolve_path};
pub use path_expand::{expand_path_var, expand_tilde};
#[cfg(unix)]
pub use root_detection::{detect_project_root, RootKind};
