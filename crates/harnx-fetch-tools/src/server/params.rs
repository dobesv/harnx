use std::collections::HashSet;

use harnx_core::safety::{TruncateOpts, DEFAULT_MAX_BYTES};
use harnx_toolset_server::name_value::{
    deserialize_name_value_list, NameValueCollector, NameValueLabels,
};
use serde::{Deserialize, Deserializer};

use super::ResultStyle;

/// Character window deliberately equal in number to the shared byte budget.
pub const DEFAULT_MAX_LENGTH: usize = DEFAULT_MAX_BYTES;

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
pub struct FetchParams {
    pub url: String,
    /// Request headers as `(name, value)` pairs in the order given. Tool
    /// input declares a list of `{name, value}` entries (so strict-mode
    /// providers can send the schema); the older `{name: value}` map form is
    /// still accepted for recorded calls and middleware. Names are unique
    /// ignoring case, checked at deserialization.
    #[serde(default, deserialize_with = "deserialize_headers")]
    pub headers: Vec<(String, String)>,
    #[serde(default)]
    pub proxy: Option<String>,
    #[serde(default)]
    pub max_length: Option<usize>,
    #[serde(default)]
    pub start_index: Option<usize>,
    #[serde(default)]
    pub head_lines: Option<usize>,
    #[serde(default)]
    pub tail_lines: Option<usize>,
    #[serde(default)]
    pub max_output_bytes: Option<usize>,
    /// Chosen by the caller from the invocation, never read from arguments.
    #[serde(skip)]
    pub style: ResultStyle,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct YoutubeTranscriptParams {
    #[serde(flatten)]
    pub fetch: FetchParams,
    #[serde(default = "default_language")]
    pub lang: String,
}

const LABELS: NameValueLabels = NameValueLabels {
    list: "headers",
    item: "header",
};

/// Headers in the order given. HTTP header names are case-insensitive, so a
/// name repeated in any casing is a duplicate.
#[derive(Default)]
struct HeaderCollector {
    headers: Vec<(String, String)>,
    seen: HashSet<String>,
}

impl NameValueCollector for HeaderCollector {
    fn push(&mut self, name: String, value: String) -> Result<(), String> {
        if !self.seen.insert(name.to_ascii_lowercase()) {
            return Err(format!(
                "duplicate header name `{name}` in headers (names are case-insensitive)"
            ));
        }
        self.headers.push((name, value));
        Ok(())
    }
}

/// Read `headers` from either the declared list of `{name, value}` entries
/// or the legacy `{name: value}` map. Null means no headers. A repeated name
/// fails in both forms instead of one value silently replacing the other.
fn deserialize_headers<'de, D>(deserializer: D) -> Result<Vec<(String, String)>, D::Error>
where
    D: Deserializer<'de>,
{
    let headers = deserialize_name_value_list::<_, HeaderCollector>(deserializer, LABELS)?;
    Ok(headers
        .map(|collected| collected.headers)
        .unwrap_or_default())
}

fn default_language() -> String {
    "en".to_owned()
}

impl FetchParams {
    pub fn validate(&self) -> Result<(), String> {
        if self.url.trim().is_empty() {
            return Err("'url' parameter is required and must be non-empty".to_owned());
        }
        Ok(())
    }

    /// Whether the call names any windowing argument. Such calls keep the
    /// in-band truncation they always had; the rest go to the output policy.
    pub fn has_window(&self) -> bool {
        self.max_length.is_some()
            || self.start_index.is_some()
            || self.head_lines.is_some()
            || self.tail_lines.is_some()
            || self.max_output_bytes.is_some()
    }

    pub fn truncation_opts(&self) -> TruncateOpts {
        let defaults = TruncateOpts::default();
        TruncateOpts {
            head_lines: self.head_lines.unwrap_or(defaults.head_lines),
            tail_lines: self.tail_lines.unwrap_or(defaults.tail_lines),
            max_output_bytes: self.max_output_bytes.unwrap_or(defaults.max_output_bytes),
            ..defaults
        }
    }

    pub fn compatibility_window(&self, value: &str) -> (String, bool) {
        let start = self.start_index.unwrap_or(0);
        let max = self.max_length.unwrap_or(DEFAULT_MAX_LENGTH);
        let chars: Vec<char> = value.chars().collect();
        if start >= chars.len() {
            return (String::new(), !chars.is_empty());
        }
        let end = if max == 0 {
            chars.len()
        } else {
            start.saturating_add(max).min(chars.len())
        };
        (
            chars[start..end].iter().collect(),
            start > 0 || end < chars.len(),
        )
    }
}

impl YoutubeTranscriptParams {
    pub fn validate(&self) -> Result<(), String> {
        self.fetch.validate()?;
        if self.lang.trim().is_empty() {
            return Err("'lang' must be non-empty".to_owned());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_defaults_use_shared_byte_budget_without_clamping() {
        let params = FetchParams::default();
        let input = "x".repeat(DEFAULT_MAX_BYTES);
        let opts = params.truncation_opts();
        assert_eq!(opts, TruncateOpts::default());
        assert_eq!(opts.max_output_bytes, DEFAULT_MAX_BYTES);
        assert_eq!(harnx_core::safety::truncate_output(&input, &opts), input);
    }

    #[test]
    fn compatibility_default_and_zero_unlimited_keep_character_semantics() {
        assert_eq!(DEFAULT_MAX_LENGTH, 131_072);
        let value = "日".repeat(DEFAULT_MAX_LENGTH + 1);
        let mut params = FetchParams::default();
        assert_eq!(
            params.compatibility_window(&value),
            ("日".repeat(DEFAULT_MAX_LENGTH), true)
        );
        params.max_length = Some(0);
        assert_eq!(params.compatibility_window(&value), (value, false));
    }

    #[test]
    fn compatibility_window_matches_upstream_semantics() {
        let mut params = FetchParams {
            url: "https://example.com".to_owned(),
            ..FetchParams::default()
        };
        params.start_index = Some(2);
        params.max_length = Some(3);
        assert_eq!(params.compatibility_window("abcdef").0, "cde");
        params.max_length = Some(0);
        assert_eq!(params.compatibility_window("abcdef").0, "cdef");
        params.start_index = Some(10);
        assert_eq!(params.compatibility_window("abcdef").0, "");
    }

    #[test]
    fn defaults_youtube_language() {
        let params: YoutubeTranscriptParams = serde_json::from_value(serde_json::json!({
            "url": "https://youtube.com/watch?v=test"
        }))
        .unwrap();
        assert_eq!(params.lang, "en");
    }

    fn headers_of(input: serde_json::Value) -> Result<Vec<(String, String)>, String> {
        serde_json::from_value::<FetchParams>(
            serde_json::json!({"url": "https://example.com", "headers": input}),
        )
        .map(|params| params.headers)
        .map_err(|error| error.to_string())
    }

    fn pair(name: &str, value: &str) -> (String, String) {
        (name.to_owned(), value.to_owned())
    }

    #[test]
    fn headers_accept_name_value_list_in_order() {
        let headers = headers_of(serde_json::json!([
            {"name": "X-B", "value": "2"},
            {"name": "Accept", "value": "text/html"},
        ]))
        .unwrap();
        assert_eq!(headers, vec![pair("X-B", "2"), pair("Accept", "text/html")]);
    }

    #[test]
    fn headers_accept_legacy_map() {
        let headers = headers_of(serde_json::json!({"Accept": "text/html"})).unwrap();
        assert_eq!(headers, vec![pair("Accept", "text/html")]);
    }

    #[test]
    fn headers_null_missing_and_empty_mean_none() {
        assert!(headers_of(serde_json::Value::Null).unwrap().is_empty());
        assert!(headers_of(serde_json::json!([])).unwrap().is_empty());
        assert!(headers_of(serde_json::json!({})).unwrap().is_empty());
        let params: FetchParams =
            serde_json::from_value(serde_json::json!({"url": "https://example.com"})).unwrap();
        assert!(params.headers.is_empty());
    }

    #[test]
    fn headers_reject_duplicate_names_ignoring_case() {
        let list = headers_of(serde_json::json!([
            {"name": "Accept", "value": "a"},
            {"name": "accept", "value": "b"},
        ]))
        .unwrap_err();
        assert!(list.contains("duplicate header name `accept`"), "{list}");
        let map = headers_of(serde_json::json!({"Accept": "a", "ACCEPT": "b"})).unwrap_err();
        assert!(map.contains("duplicate header name"), "{map}");
    }

    #[test]
    fn headers_scalar_errors_do_not_echo_values() {
        for (input, raw) in [
            (serde_json::json!(123456789), "123456789"),
            (serde_json::json!(-987654321), "-987654321"),
            (serde_json::json!(1234.5678), "1234.5678"),
            (serde_json::json!(true), "true"),
            (serde_json::json!(false), "false"),
        ] {
            let error = headers_of(input).unwrap_err();
            assert!(error.contains("invalid type"), "{raw}: {error}");
            assert!(!error.contains(raw), "{raw}: {error}");
        }
    }

    #[test]
    fn deserialize_headers_reads_directly() {
        let list = serde_json::json!([{"name": "Accept", "value": "a"}]);
        assert_eq!(
            deserialize_headers(list).unwrap(),
            vec![pair("Accept", "a")]
        );
        assert!(deserialize_headers(serde_json::Value::Null)
            .unwrap()
            .is_empty());
        let error = deserialize_headers(serde_json::json!({"A": "1", "a": "2"}))
            .unwrap_err()
            .to_string();
        assert!(error.contains("names are case-insensitive"), "{error}");
    }

    #[test]
    fn headers_reject_malformed_entries() {
        assert!(headers_of(serde_json::json!([{"name": "Accept"}])).is_err());
        assert!(headers_of(serde_json::json!([{"name": "A", "value": "b", "extra": 1}])).is_err());
        assert!(headers_of(serde_json::json!("Accept: text/html")).is_err());
        assert!(headers_of(serde_json::json!([{"value": "text/html"}])).is_err());
        assert!(headers_of(serde_json::json!([{"name": 1, "value": "b"}])).is_err());
        assert!(headers_of(serde_json::json!([{"name": "A", "value": true}])).is_err());
        assert!(headers_of(serde_json::json!(["Accept"])).is_err());
        assert!(headers_of(serde_json::json!([["Accept", "text/html"]])).is_err());
    }

    #[test]
    fn header_errors_do_not_echo_values() {
        for (input, message) in [
            (
                serde_json::json!("Authorization: Bearer secret"),
                "headers must be a list of {name, value} entries, not a string",
            ),
            (
                serde_json::json!(["Authorization: Bearer secret"]),
                "headers entry 0 must be an object",
            ),
            (
                serde_json::json!([{"name": "X", "value": "1"}, ["Authorization", "secret"]]),
                "headers entry 1 must be an object",
            ),
            (
                serde_json::json!([{"name": "Authorization", "value": ["secret"]}]),
                "headers entry 0 must be an object",
            ),
            (
                serde_json::json!({"Authorization": ["secret"]}),
                "header `Authorization` must be a string",
            ),
        ] {
            let error = headers_of(input.clone()).unwrap_err();
            assert!(error.contains(message), "{input}: {error}");
            assert!(!error.contains("secret"), "{input}: {error}");
        }
    }

    #[test]
    fn youtube_params_flatten_accepts_header_list() {
        let params: YoutubeTranscriptParams = serde_json::from_value(serde_json::json!({
            "url": "https://example.com",
            "headers": [{"name": "X-A", "value": "1"}],
        }))
        .unwrap();
        assert_eq!(params.fetch.headers, vec![pair("X-A", "1")]);
        assert_eq!(params.lang, "en");
    }
}
