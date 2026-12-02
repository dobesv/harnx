//! Running one compiled expression.

use jaq_core::{data, Ctx, Vars};
use jaq_json::Val;
use serde_json::Value;

use crate::compile::JsonFilter;
use crate::error::{DocumentFailure, RunFailure, StageFailure};
use crate::val_depth::{drop_flat, val_depth};

/// Run a compiled filter on `input`. It must produce exactly one output, and
/// no error may follow that output.
///
/// The output's depth is checked against `max_depth` on the jaq value, with
/// an explicit stack, before anything recursive (JSON text, the
/// `serde_json` parse, the caller's [`crate::check_document`]) touches it.
pub(crate) fn run_filter(
    filter: &JsonFilter,
    input: Value,
    max_depth: usize,
) -> Result<Value, StageFailure> {
    let input_val = json_to_val(&input).map_err(StageFailure::Run)?;
    drop(input);
    let ctx = Ctx::<data::JustLut<Val>>::new(&filter.lut, Vars::new([]));
    let first = single_output(filter.id.run((ctx, input_val))).map_err(StageFailure::Run)?;
    bounded_val_to_json(first, max_depth)
}

/// The only output of `outputs`, or the reason there isn't exactly one.
///
/// Looking past the first output also catches a late runtime error, and
/// stops as soon as a second output exists so an unbounded stream can't
/// stall the caller. Discarded outputs are freed with [`drop_flat`].
// qual:allow(iosp) — the iterator must be dropped between taking the outputs and flat-dropping them; splitting this up would hide that order.
fn single_output<'a, E>(
    mut outputs: impl Iterator<Item = Result<Val, jaq_core::Exn<'a, E>>>,
) -> Result<Val, RunFailure> {
    let first = match outputs.next() {
        Some(Ok(value)) => value,
        Some(Err(exn)) => return Err(classify_exn(exn)),
        None => return Err(RunFailure::NoOutput),
    };
    let (rest, second) = match outputs.next() {
        Some(Ok(second)) => (Err(RunFailure::MultipleOutputs), Some(second)),
        Some(Err(exn)) => (Err(classify_exn(exn)), None),
        None => (Ok(()), None),
    };
    // The iterator can still hold aliases of the outputs (a `foreach`
    // accumulator, a pending comma branch). Drop it first so the flat drops
    // below own the last reference instead of leaving the iterator to free a
    // deep tree recursively.
    drop(outputs);
    if let Some(second) = second {
        drop_flat(second);
    }
    match rest {
        Ok(()) => Ok(first),
        Err(failure) => {
            drop_flat(first);
            Err(failure)
        }
    }
}

/// Convert `serde_json::Value` to `Val` through JSON text. This can't fail
/// for a `serde_json` value, but a failure is reported rather than
/// substituting a different input.
fn json_to_val(value: &Value) -> Result<Val, RunFailure> {
    let json = value.to_string();
    jaq_json::read::parse_single(json.as_bytes()).map_err(|_| RunFailure::NotValidJson)
}

/// Reject an output deeper than `max_depth` without recursing into it,
/// then convert the rest.
// qual:allow(iosp) — the depth check must sit directly in front of the recursive conversion it guards.
fn bounded_val_to_json(value: Val, max_depth: usize) -> Result<Value, StageFailure> {
    let depth = val_depth(&value);
    if depth > max_depth {
        drop_flat(value);
        return Err(StageFailure::Output(DocumentFailure::TooDeep {
            depth,
            limit: max_depth,
        }));
    }
    val_to_json(&value).ok_or(StageFailure::Run(RunFailure::NotValidJson))
}

/// Convert `Val` to `serde_json::Value` through its `Display` impl. Values
/// JSON can't represent (NaN, non-string keys, byte strings) fail to parse.
///
/// serde_json's default 128-level recursion cap is turned off: it would turn
/// an output at the documented depth limit into a `NotValidJson` failure.
/// [`bounded_val_to_json`] has already bounded the depth, so neither the
/// `Display` walk nor this parse can recurse past the configured limit.
fn val_to_json(value: &Val) -> Option<Value> {
    let text = value.to_string();
    let mut deserializer = serde_json::Deserializer::from_str(&text);
    deserializer.disable_recursion_limit();
    let mut values = deserializer.into_iter::<Value>();
    let parsed = values.next()?.ok()?;
    values.next().is_none().then_some(parsed)
}

/// Classify an execution exception without ever exiting the process.
///
/// `halt` is removed from the function table, so a halt is unreachable;
/// classifying it anyway means a future jaq builtin can at most fail this
/// stage. jaq's own `unwrap_valr` exits the process on halt.
fn classify_exn<E>(exn: jaq_core::Exn<E>) -> RunFailure {
    if exn.get_halt().is_ok() {
        RunFailure::Halt
    } else {
        RunFailure::Runtime
    }
}
