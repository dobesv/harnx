//! Isolated script execution, independent of the harnx runtime.
//!
//! Each run starts in a fresh, in-memory `/tmp`, with `set -e` enabled. Scripts
//! can opt out with `set +e`. Only registered commands can reach host services;
//! Bash and embedded Monty Python have no host filesystem or network access.
//! Python can call only explicitly registered host functions.

mod bashkit_backend;
pub mod cli_map;
pub mod commands;
pub mod description;
mod env;
pub mod fs_attachments;
pub mod help;
mod host;
mod python_tools;
mod schema;
pub mod shebang;
pub mod tool_inference;

use std::{collections::HashMap, path::Path, path::PathBuf, sync::Arc};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

pub use bashkit::{ExcType, ExtFunctionResult, MontyException, MontyObject, ObjectRef};
pub use bashkit::{FileSystem, FsLimits, InMemoryFs, ReadOnlyFs};
pub use bashkit_backend::BashKitBackend;
pub use env::ScriptEnv;
pub use host::{ScriptControl, ScriptHostContext, ScriptPythonFunctions, ScriptPythonHandler};
pub use python_tools::{
    bind_python_call, python_value, tools_prelude, PythonCallError, PYTHON_CALL_FUNCTION,
};
pub use tokio_util::sync::CancellationToken;

/// The allocator the embedded Python VM meters its memory through. A binary
/// that runs scripts installs it, or a wrapper around it, as its global
/// allocator: without it `python3` refuses to run, so a script's memory limit
/// can't be enforced.
pub type VmAllocator = bashkit::MeteredAllocator;

/// The value to install for [`VmAllocator`].
pub const VM_ALLOCATOR: VmAllocator = bashkit::MeteredAllocator;

// This crate's own tests run `python3`, so their binary needs it too.
#[cfg(test)]
#[global_allocator]
static TEST_ALLOCATOR: VmAllocator = VM_ALLOCATOR;

/// Maximum number of simultaneously nested interpreter runs (including the root).
pub const MAX_SCRIPT_NESTING: usize = 16;

/// Resource limits for one invocation. Other interpreter/VFS limits retain
/// BashKit's defaults (including 10 MB per file and 100 MB total VFS storage).
#[derive(Clone, Debug)]
pub struct ScriptLimits {
    /// Wall time in seconds, defaulting to 24 hours. Zero disables the deadline
    /// in practice (100 years); larger values are capped at the same duration.
    pub timeout_secs: u64,
    pub max_commands: usize,
    pub max_stdout_bytes: usize,
    pub max_stderr_bytes: usize,
    /// Monty heap and collected print-output ceiling per Python invocation.
    /// Defaults to 64 MiB. Separate from BashKit's VFS and intermediate budgets.
    pub max_python_memory_bytes: usize,
}

impl Default for ScriptLimits {
    fn default() -> Self {
        Self {
            timeout_secs: 86_400,
            max_commands: 10_000,
            max_stdout_bytes: 1_048_576,
            max_stderr_bytes: 1_048_576,
            max_python_memory_bytes: 64 * 1024 * 1024,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptStatus {
    Ok,
    Error,
    TimedOut,
    Cancelled,
    /// A trusted host operation stopped the run, not a script error or exit code.
    Stopped,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScriptRun {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub limit_hit: Option<String>,
    /// Fatal command or interpreter diagnostic, independent of stream caps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub status: ScriptStatus,
    /// Sorted regular files the script left in its in-memory filesystem,
    /// which are discarded with the run. Excludes mounts and BashKit's seed
    /// entries. Filled only for runs that ended on their own (any exit code);
    /// empty after cancellation, timeout or a host stop, and when listing
    /// them failed or exceeded its work budget.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vfs_files: Vec<String>,
}

/// A trusted caller-supplied virtual filesystem, mounted at an absolute path.
/// Paths within `fs` are relative to its root. Wrap in [`ReadOnlyFs`] to deny
/// mutations. No host filesystem implementation is compiled into this crate.
pub struct FsMount {
    pub path: PathBuf,
    pub fs: Arc<dyn FileSystem>,
}

/// Context for a single command invocation, never shared mutable shell state.
pub struct ScriptCommandContext<'a> {
    pub env: &'a HashMap<String, String>,
    pub cwd: &'a Path,
    pub fs: Arc<dyn FileSystem>,
    /// Cancelled when this run ends, times out, fails fatally, or is dropped.
    /// Commands that spawn work must arrange cleanup using this signal. Prefer
    /// inline futures: dropping a run drops all interpreter-owned job futures.
    pub cancel: CancellationToken,
    /// Host-only stop signal and nesting context, shared with Python handlers.
    pub control: ScriptControl,
}

#[derive(Clone, Debug, Default)]
pub struct ScriptCommandOutput {
    pub stdout: String,
    pub stderr: String,
    pub exit_code: i32,
}

/// Registered async commands are shared across pipelines and background jobs.
/// Implementations must allow simultaneous calls; don't hold a lock over `run`.
#[async_trait]
pub trait ScriptCommand: Send + Sync {
    fn name(&self) -> &str;

    /// `stdin` contains exact pipeline bytes; args exclude the command name.
    /// Ordinary failures return a nonzero exit code. `Err(message)` is fatal:
    /// it stops the entire script, even under `set +e` or in a background job.
    async fn run(
        &self,
        args: &[String],
        stdin: Option<&[u8]>,
        ctx: ScriptCommandContext<'_>,
    ) -> Result<ScriptCommandOutput, String>;
}

/// Inputs for one invocation, including caller-supplied commands and mounts.
pub struct ScriptRequest<'a> {
    pub script: &'a str,
    pub limits: ScriptLimits,
    pub commands: Vec<Arc<dyn ScriptCommand>>,
    /// Explicit Python capabilities. `None` preserves Python without host calls.
    pub python_functions: Option<ScriptPythonFunctions>,
    pub fs_mounts: Vec<FsMount>,
    /// Variables exported before the script runs, readable from Bash and
    /// from Python's `os.getenv`.
    pub env: ScriptEnv,
    pub cancel: CancellationToken,
}

#[async_trait]
pub trait ScriptBackend: Send + Sync {
    async fn run(&self, request: ScriptRequest<'_>) -> ScriptRun;
}
