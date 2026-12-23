use super::{object_schema_with_desc, Cow, Deserialize, JsonSchema, Schema, SchemaGenerator};

pub(crate) const GREP_DESCRIPTION: &str = "Search file contents with regex by default. Set mode=ranked to discover relevant code, docs, and tests from literal terms, with one best match per file and optional context. Prefer this tool over running bash grep.";

#[derive(Debug, Deserialize)]
pub struct SearchFilesParams {
    pub pattern: String,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub include: Option<String>,
    #[serde(default)]
    pub context_lines: Option<usize>,
    #[serde(default)]
    pub ignore_case: Option<bool>,
    #[serde(default)]
    pub max_results: Option<usize>,
    #[serde(default)]
    pub mode: Option<SearchMode>,
}

#[derive(Clone, Copy, Debug, Deserialize, JsonSchema, PartialEq, Eq)]
#[schemars(crate = "rmcp::schemars", inline)]
#[serde(rename_all = "lowercase")]
pub enum SearchMode {
    Regex,
    Ranked,
}

impl JsonSchema for SearchFilesParams {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("SearchFilesParams")
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let pattern = generator.subschema_for::<String>();
        let path = generator.subschema_for::<Option<String>>();
        let include = generator.subschema_for::<Option<String>>();
        let context_lines = generator.subschema_for::<Option<usize>>();
        let ignore_case = generator.subschema_for::<Option<bool>>();
        let max_results = generator.subschema_for::<Option<usize>>();
        let mode = generator.subschema_for::<Option<SearchMode>>();
        object_schema_with_desc(
            vec![
                (
                    "pattern",
                    "Regex pattern by default. In ranked mode, use a nonempty query of up to 12 distinct whitespace-separated literal terms (1 KiB maximum). Terms match substrings.",
                    pattern,
                ),
                (
                    "path",
                    "Directory or file to search in. Defaults to project root.",
                    path,
                ),
                (
                    "include",
                    "Basename glob to filter files during directory searches (e.g. '*.rs').",
                    include,
                ),
                (
                    "context_lines",
                    "Number of lines of context on each side of a match. Ranked mode allows up to 20 per side.",
                    context_lines,
                ),
                (
                    "ignore_case",
                    "Case-insensitive search. Defaults to true in ranked mode and false in regex mode.",
                    ignore_case,
                ),
                (
                    "max_results",
                    "Maximum rows in regex mode. In ranked mode this limits matched files, defaults to 5, and is capped at 100.",
                    max_results,
                ),
                (
                    "mode",
                    "Use regex for line matches (default), or ranked for the best matching line from each selected file.",
                    mode,
                ),
            ],
            &["pattern"],
        )
    }
}

#[cfg(test)]
mod search_mode_tests {
    use super::*;
    use rmcp::model::Tool;
    use serde_json::{json, Map};

    #[test]
    fn search_mode_decodes_optional_lowercase_values() {
        for (args, expected) in [
            (json!({"pattern": "needle"}), None),
            (json!({"pattern": "needle", "mode": null}), None),
            (
                json!({"pattern": "needle", "mode": "regex"}),
                Some(SearchMode::Regex),
            ),
            (
                json!({"pattern": "needle", "mode": "ranked"}),
                Some(SearchMode::Ranked),
            ),
        ] {
            let params = serde_json::from_value::<SearchFilesParams>(args).unwrap();
            assert_eq!(params.mode, expected);
        }
        for args in [
            json!({"pattern": "needle", "mode": "Ranked"}),
            json!({"pattern": "needle", "mode": "unknown"}),
            json!({"mode": "ranked"}),
        ] {
            assert!(serde_json::from_value::<SearchFilesParams>(args).is_err());
        }
    }

    #[test]
    fn search_mode_is_an_optional_nullable_string_enum() {
        let schema = Tool::new("grep", GREP_DESCRIPTION, Map::new())
            .with_input_schema::<SearchFilesParams>()
            .schema_as_json_value();
        assert_eq!(schema["required"], json!(["pattern"]));
        assert_eq!(
            schema["properties"]["mode"]["type"],
            json!(["string", "null"])
        );
        assert_eq!(
            schema["properties"]["mode"]["enum"],
            json!(["regex", "ranked", null])
        );
    }
}
