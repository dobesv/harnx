//! Compiling one expression with host effects removed.

use jaq_core::load::{Arena, File, Loader};
use jaq_core::{data, Compiler};
use jaq_json::Val;

use crate::error::CompileFailure;
use crate::fromjson;
use crate::limits::PatchLimits;

pub(crate) type JsonFilter = jaq_core::Filter<data::JustLut<Val>>;

/// Host-effect builtins removed from the compiled function table.
///
/// `env` reads process environment variables (credential-bearing), `now`
/// reads the wall clock, `debug_empty` and `stderr_empty` write to
/// operator-visible logs, `halt` terminates the host process, and
/// `localtime`/`strflocaltime`/`strptime` consult the machine's timezone
/// (`strptime` reaches Jiff's global timezone database, and with it
/// `TZDIR`/zoneinfo reads, even for an explicit UTC offset). `input`/`inputs`
/// are not installed by this evaluator but are listed so the exclusion is
/// enforced, not incidental. jaq-json's `fromjson` is swapped for the
/// depth-bounded one in [`crate::fromjson`].
const DISABLED_FUNS: [&str; 10] = [
    "env",
    "now",
    "halt",
    "debug_empty",
    "stderr_empty",
    "localtime",
    "strflocaltime",
    "strptime",
    "input",
    "inputs",
];

/// Prelude definitions removed alongside the disabled natives: the jq
/// surface names that wrap them.
const DISABLED_DEFS: [&str; 5] = ["stderr", "debug", "halt", "halt_error", "input"];

/// Reject an expression whose source is over the size limit.
pub fn check_expression_size(expression: &str, limits: &PatchLimits) -> Result<(), CompileFailure> {
    let bytes = expression.len();
    if bytes > limits.max_expression_bytes {
        return Err(CompileFailure::TooLarge {
            bytes,
            limit: limits.max_expression_bytes,
        });
    }
    Ok(())
}

/// Parse, load and compile one expression. Every problem collapses to
/// [`CompileFailure::Invalid`] so no jaq diagnostic, which quotes the source,
/// can escape.
pub(crate) fn compile_filter(expression: &str) -> Result<JsonFilter, CompileFailure> {
    let arena = Arena::default();
    let defs = jaq_core::defs()
        .chain(jaq_std::defs())
        .chain(jaq_json::defs())
        .filter(|def| !DISABLED_DEFS.contains(&def.name));
    let loader = Loader::new(defs);
    // The loader performs no file or network I/O: its module reader always
    // fails, so `import`/`include` cannot pull in outside code.
    let modules = loader
        .load(
            &arena,
            File {
                code: expression,
                path: (),
            },
        )
        .or(Err(CompileFailure::Invalid))?;
    // Data imports (`import "…" as $name;`) are not resolved by `load`, so
    // walk them with jaq's own import walker and refuse each; the callback
    // never reads any file.
    jaq_core::load::import(&modules, |_| Err("data imports are rejected".to_string()))
        .or(Err(CompileFailure::Invalid))?;
    let funs = jaq_core::funs::<data::JustLut<Val>>()
        .chain(jaq_std::funs())
        .chain(jaq_json::funs())
        .filter(|fun| !DISABLED_FUNS.contains(&fun.0) && fun.0 != fromjson::NAME)
        .chain(std::iter::once(fromjson::fromjson()));
    Compiler::<_, data::JustLut<Val>>::default()
        .with_funs(funs)
        .with_global_vars(std::iter::empty::<&str>())
        .compile(modules)
        .or(Err(CompileFailure::Invalid))
}
