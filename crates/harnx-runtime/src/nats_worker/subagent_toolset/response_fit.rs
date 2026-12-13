//! Response-only fitting shared by synchronous completion and async observation.

pub(crate) const RESULT_MAX_BYTES: usize = super::session_read::DEFAULT_MAX_OUTPUT_BYTES as usize;

/// Longest UTF-8 prefix whose complete serialized envelope fits. The caller
/// reserves flags and recovery guidance in `size` even for the empty prefix.
/// `None` means metadata alone cannot fit; it must not be silently shortened.
pub(super) fn response_prefix(
    response: &str,
    max_bytes: usize,
    mut size: impl FnMut(&str) -> usize,
) -> Option<&str> {
    if size("") > max_bytes {
        return None;
    }
    let mut low = 0;
    let mut high = response.len();
    while low < high {
        let mid = low + (high - low).div_ceil(2);
        let end = response.ceil_char_boundary(mid);
        if size(&response[..end]) <= max_bytes {
            low = end;
        } else {
            high = response.floor_char_boundary(end - 1);
        }
    }
    Some(&response[..low])
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prefixes_fit_actual_escaping_and_utf8_at_exact_boundary() {
        let response = "\"\\\n\té😀中".repeat(40);
        let size = |prefix: &str| {
            serde_json::to_vec(&json!({"response": prefix, "response_truncated": true}))
                .unwrap()
                .len()
        };
        for cap in 0..=size(&response) + 1 {
            let prefix = response_prefix(&response, cap, size);
            if cap < size("") {
                assert!(prefix.is_none());
                continue;
            }
            let prefix = prefix.unwrap();
            assert!(response.starts_with(prefix));
            assert!(size(prefix) <= cap);
            if let Some(next) = response[prefix.len()..].chars().next() {
                assert!(size(&response[..prefix.len() + next.len_utf8()]) > cap);
            }
        }
    }
}
