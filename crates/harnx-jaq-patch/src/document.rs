//! Per-stage data limits on JSON values.

use serde_json::Value;

use crate::error::DocumentFailure;
use crate::limits::PatchLimits;

/// Check a value against the per-stage size and depth limits. Size is
/// measured as compact serialized JSON without building the text.
pub fn check_document(value: &Value, limits: &PatchLimits) -> Result<(), DocumentFailure> {
    let bytes = serialized_len(value)?;
    if bytes > limits.max_document_bytes {
        return Err(DocumentFailure::TooLarge {
            bytes,
            limit: limits.max_document_bytes,
        });
    }
    let depth = document_depth(value);
    if depth > limits.max_document_depth {
        return Err(DocumentFailure::TooDeep {
            depth,
            limit: limits.max_document_depth,
        });
    }
    Ok(())
}

/// A writer that only counts bytes.
struct ByteCounter(usize);

impl std::io::Write for ByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len();
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn serialized_len(value: &Value) -> Result<usize, DocumentFailure> {
    let mut counter = ByteCounter(0);
    serde_json::to_writer(&mut counter, value).map_err(|_| DocumentFailure::NotSerializable)?;
    Ok(counter.0)
}

/// Nesting depth of a JSON value: objects and arrays count one level each,
/// and a scalar counts one.
fn document_depth(value: &Value) -> usize {
    match value {
        Value::Object(map) => 1 + map.values().map(document_depth).max().unwrap_or(0),
        Value::Array(items) => 1 + items.iter().map(document_depth).max().unwrap_or(0),
        _ => 1,
    }
}
