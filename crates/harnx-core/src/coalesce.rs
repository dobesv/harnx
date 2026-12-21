//! Display coalescing of consecutive tool calls.
//!
//! A tool declares a [`CoalesceRule`] in `ToolSpec.meta["harnx:coalesce"]`.
//! [`coalesce_key`] turns that rule and a call's parsed arguments into an
//! opaque key, and [`fold_runs`] groups an ordered row list into runs of
//! consecutive calls that share a key. Renderers (TUI, Web, external clients)
//! only compare keys; they never evaluate rules.
//!
//! # Grouping rule
//!
//! 1. Every row that belongs to a tool call (result, failure, link and
//!    sub-agent rows) is bound to that call by call ID, never by adjacency.
//!    Bound rows never open, join or close a run, wherever they appear. A
//!    result-like row whose call isn't in the view is treated as an unkeyed
//!    call at its position and closes the run.
//! 2. Walk the remaining rows in order. A run is a maximal sequence of calls
//!    with the same key.
//! 3. [`RowClass::Neutral`] rows (reasoning) don't close a run.
//! 4. Any other row ([`RowClass::Break`], an unkeyed call, a call with a
//!    different key) closes the run.

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

pub use harnx_toolset::{CoalesceRule, COALESCE_META_KEY};

/// Bytes of the SHA-256 digest kept in a key (32 hex characters).
const KEY_DIGEST_BYTES: usize = 16;

/// The opaque key for one call, or `None` when the call doesn't coalesce.
///
/// `args` must be the parsed argument object, the same value the engine
/// passes to `ToolEvent::Started`. `None` means no rule, or a listed argument
/// that is absent or null. Otherwise the key is a fixed-length lowercase hex
/// digest of the group (or the full registered `tool_name`, so
/// `metis_session_wait` and `oracle_session_wait` never collide) and the
/// listed argument values in order: the first 16 bytes of the SHA-256 of the
/// compact JSON array `[group_or_tool_name, arg1, arg2, ...]`, with every
/// object's keys sorted. It is stable across processes and builds;
/// clients must treat it as opaque and only compare it for equality.
pub fn coalesce_key(rule: Option<&CoalesceRule>, tool_name: &str, args: &Value) -> Option<String> {
    let rule = rule?;
    let mut material = Vec::with_capacity(rule.key_args.len() + 1);
    material.push(Value::String(
        rule.group.as_deref().unwrap_or(tool_name).to_string(),
    ));
    for name in &rule.key_args {
        match args.get(name) {
            None | Some(Value::Null) => return None,
            Some(value) => material.push(value.clone()),
        }
    }
    let mut material = Value::Array(material);
    // The workspace enables serde_json/preserve_order, so object key order
    // would otherwise change the digest of equal arguments.
    material.sort_all_objects();
    let encoded = serde_json::to_vec(&material).ok()?;
    let digest = Sha256::digest(&encoded);
    Some(
        digest[..KEY_DIGEST_BYTES]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

/// How [`fold_runs`] treats one row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowClass {
    /// A tool call row. `key` is `None` when the call doesn't coalesce.
    ToolCall {
        call_id: String,
        key: Option<String>,
    },
    /// A row owned by a tool call: result, failure, link, sub-agent rows.
    Owned { call_id: String },
    /// A row that doesn't close a run (reasoning).
    Neutral,
    /// Any other visible row: assistant text, user message, runtime note.
    Break,
}

/// One call in a [`Run`] with the rows bound to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunMember {
    pub call_id: String,
    /// Index of the call's own row in the input.
    pub call_index: usize,
    /// Indices of the rows bound to this call, in input order.
    pub owned_indices: Vec<usize>,
}

/// A maximal sequence of consecutive calls with the same key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub key: String,
    /// Members in input order; never empty.
    pub members: Vec<RunMember>,
}

impl Run {
    /// Member call IDs in order.
    pub fn call_ids(&self) -> Vec<&str> {
        self.members.iter().map(|m| m.call_id.as_str()).collect()
    }

    /// The last member: the row that stands for the run when folded.
    pub fn latest(&self) -> &RunMember {
        self.members.last().expect("a run has at least one member")
    }

    /// Input indices of every call and owned row in the run, ascending.
    pub fn item_indices(&self) -> Vec<usize> {
        let mut indices: Vec<usize> = self
            .members
            .iter()
            .flat_map(|m| std::iter::once(m.call_index).chain(m.owned_indices.iter().copied()))
            .collect();
        indices.sort_unstable();
        indices
    }
}

/// Group rows into runs per the module's grouping rule.
///
/// Returns every run of keyed calls, including runs of one call; a consumer
/// folds only runs with more than one member. Unkeyed calls and orphan owned
/// rows appear in no run. A second call row with an already-seen call ID is
/// treated as an unkeyed call.
pub fn fold_runs(rows: &[RowClass]) -> Vec<Run> {
    let call_rows = first_call_rows(rows);
    let (mut owned_by_call, bound) = bind_owned_rows(rows, &call_rows);

    let mut runs: Vec<Run> = Vec::new();
    let mut open = false;
    for (index, row) in rows.iter().enumerate() {
        if bound[index] {
            continue;
        }
        let keyed = match row {
            RowClass::Neutral => continue,
            RowClass::ToolCall {
                call_id,
                key: Some(key),
            } if !key.is_empty() && call_rows.get(call_id.as_str()) == Some(&index) => {
                Some((call_id, key))
            }
            // Unkeyed, blank-keyed or duplicate call, orphan owned row, or
            // visible text. A blank key can only come from malformed wire data.
            _ => None,
        };
        let Some((call_id, key)) = keyed else {
            open = false;
            continue;
        };
        let member = RunMember {
            call_id: call_id.clone(),
            call_index: index,
            owned_indices: owned_by_call.remove(&index).unwrap_or_default(),
        };
        match runs.last_mut() {
            Some(run) if open && run.key == *key => run.members.push(member),
            _ => {
                runs.push(Run {
                    key: key.clone(),
                    members: vec![member],
                });
                open = true;
            }
        }
    }
    runs
}

/// Call ID to the index of its first call row.
fn first_call_rows(rows: &[RowClass]) -> HashMap<&str, usize> {
    let mut call_rows = HashMap::new();
    for (index, row) in rows.iter().enumerate() {
        if let RowClass::ToolCall { call_id, .. } = row {
            call_rows.entry(call_id.as_str()).or_insert(index);
        }
    }
    call_rows
}

/// Bind each owned row to its call's row index, wherever it appears. Returns
/// the rows per call and a flag per input row for "bound". Orphan owned rows
/// stay unbound and act as boundaries.
fn bind_owned_rows(
    rows: &[RowClass],
    call_rows: &HashMap<&str, usize>,
) -> (HashMap<usize, Vec<usize>>, Vec<bool>) {
    let mut owned_by_call: HashMap<usize, Vec<usize>> = HashMap::new();
    let mut bound = vec![false; rows.len()];
    for (index, row) in rows.iter().enumerate() {
        let RowClass::Owned { call_id } = row else {
            continue;
        };
        if let Some(&call_index) = call_rows.get(call_id.as_str()) {
            owned_by_call.entry(call_index).or_default().push(index);
            bound[index] = true;
        }
    }
    (owned_by_call, bound)
}

#[cfg(test)]
mod tests;
