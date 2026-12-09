use std::io::{self, Write};

use serde::Serialize;
use serde_json::{json, Value};

use super::error::{DispatchConfigError, DispatchError, DispatchResult};

const KIB: usize = 1024;
const STOCK_PAYLOAD: usize = 1024 * KIB;
// NATS journals retain the request alongside the reply. Reserve space for
// call/session metadata, CAS headers, and outer RPC frames on both paths.
const HOST_HEADROOM: usize = 16 * KIB;
const MAX_REQUEST: usize = 384 * KIB;
const MAX_RESULT: usize = harnx_core::safety::DEFAULT_MAX_BYTES - 8 * KIB;
pub(super) const BODY_BYTES: usize = 256 * KIB;
pub(super) const HEADER_BYTES: usize = 16 * KIB;
pub(super) const HEADER_COUNT: usize = 96;
pub(super) const TARGET_BYTES: usize = 16 * KIB;
pub(super) const JSON_DEPTH: usize = 64;
const ARGUMENT_VALUES: usize = 32 * KIB;

/// Inline budgets including JSON encoding. Defaults fit a stock 1 MiB broker
/// (including its durable invocation row) and the default MCP result cap.
#[derive(Clone, Copy, Debug)]
pub struct DispatchLimits {
    request: usize,
    result: usize,
}

impl Default for DispatchLimits {
    fn default() -> Self {
        Self::for_payload(STOCK_PAYLOAD)
    }
}

impl DispatchLimits {
    fn for_payload(bytes: usize) -> Self {
        let share = bytes.saturating_sub(HOST_HEADROOM) / 2;
        Self {
            request: share.min(MAX_REQUEST),
            result: share.min(MAX_RESULT),
        }
    }

    /// Tighten defaults using a trusted broker max-payload or row cap.
    // qual:allow(iosp) — construct and validate the exact limits returned to the operator.
    pub fn with_host_payload_limit(bytes: usize) -> Result<Self, DispatchConfigError> {
        let limits = Self::for_payload(bytes);
        if limits.result < KIB {
            return Err(DispatchConfigError::new(
                "host payload limit leaves too little room for inline calls",
            ));
        }
        Ok(limits)
    }

    pub(super) fn check_args(self, args: &Value) -> DispatchResult<()> {
        check_tree(args)?;
        check_json(
            self.request,
            args,
            "encoded tool arguments exceed the inline request budget",
        )
    }

    /// Largest inline reply, after `--host-payload-limit`. Output policy
    /// caps are clamped to it.
    pub fn reply_limit(self) -> usize {
        self.result
    }
}

/// Whether every reply shape built from the native `envelope` fits in
/// `max_bytes`. The MCP adapter derives both fields from the same native
/// value: structured callers get compact text plus `structuredContent`, the
/// rest `pretty` text (see [`pretty_text`]). This also bounds the native
/// reply, which contains only one envelope.
pub(super) fn fits_every_projection(envelope: &Value, pretty: &str, max_bytes: usize) -> bool {
    const MSG: &str = "serialized tool reply exceeds the result limit";
    let structured = json!({
        "content": [{"type": "text", "text": envelope.to_string()}],
        "structuredContent": envelope,
        "isError": false
    });
    let legacy = json!({"content": [{"type": "text", "text": pretty}], "isError": false});
    check_json(max_bytes, &structured, MSG).is_ok() && check_json(max_bytes, &legacy, MSG).is_ok()
}

/// The legacy reply's text, and the original an oversized result retains.
pub(super) fn pretty_text(envelope: &Value) -> String {
    // A serde_json Value always serializes.
    serde_json::to_string_pretty(envelope).unwrap_or_else(|_| envelope.to_string())
}

fn check_tree(value: &Value) -> DispatchResult<()> {
    let mut pending = vec![(value, 0)];
    let mut seen = 1;
    // One fallible step per node, stopping at the first limit hit.
    std::iter::from_fn(|| {
        pending.pop().map(|(node, depth)| {
            let child_depth = checked_child_depth(depth)?;
            enqueue_children(node, child_depth, &mut pending, &mut seen)
        })
    })
    .collect()
}

fn checked_child_depth(depth: usize) -> DispatchResult<usize> {
    if depth > JSON_DEPTH {
        return Err(DispatchError::limit(
            "tool argument nesting exceeds the inline limit",
        ));
    }
    Ok(depth + 1)
}

fn enqueue_children<'a>(
    node: &'a Value,
    depth: usize,
    pending: &mut Vec<(&'a Value, usize)>,
    seen: &mut usize,
) -> DispatchResult<()> {
    match node {
        Value::Array(items) => extend(pending, seen, items.iter(), depth),
        Value::Object(items) => extend(pending, seen, items.values(), depth),
        _ => Ok(()),
    }
}

fn extend<'a>(
    pending: &mut Vec<(&'a Value, usize)>,
    seen: &mut usize,
    iter: impl ExactSizeIterator<Item = &'a Value>,
    depth: usize,
) -> DispatchResult<()> {
    *seen = seen.saturating_add(iter.len());
    if *seen > ARGUMENT_VALUES {
        return Err(DispatchError::limit("too many values in tool arguments"));
    }
    pending.extend(iter.map(|item| (item, depth)));
    Ok(())
}

fn check_json(bytes: usize, data: &impl Serialize, message: &'static str) -> DispatchResult<()> {
    serde_json::to_writer(ByteBudget(bytes), data).map_err(|_| DispatchError::limit(message))
}

struct ByteBudget(usize);

impl Write for ByteBudget {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or_else(|| io::Error::other("byte budget exceeded"))?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
