//! Input schema shared by every fetch tool.

use harnx_toolset_server::name_value::name_value_item_schema;
use serde_json::{json, Map, Value};

use super::params::DEFAULT_MAX_LENGTH;

pub(crate) fn tool_schema(name: &str) -> Map<String, Value> {
    let mut properties = Map::new();
    properties.insert(
        "url".to_owned(),
        json!({"type":"string","description":"HTTP or HTTPS URL to fetch."}),
    );
    properties.insert(
        "headers".to_owned(),
        json!({
            "type":"array",
            "items": name_value_item_schema("Header name, for example `Accept`.", "Header value."),
            "description":"Request headers as a list of {name, value} entries. Names must be unique ignoring case."
        }),
    );
    properties.insert(
        "proxy".to_owned(),
        json!({"type":"string","description":"Proxy URL. Rejected unless server started with --allow-private-ip."}),
    );
    properties.insert(
        "max_length".to_owned(),
        json!({"type":"integer","minimum":0,"default":DEFAULT_MAX_LENGTH,"description":"Compatibility character limit applied before smart truncation. Zero means unlimited."}),
    );
    properties.insert(
        "start_index".to_owned(),
        json!({"type":"integer","minimum":0,"default":0,"description":"Compatibility character offset applied before smart truncation."}),
    );
    properties.insert(
        "head_lines".to_owned(),
        json!({"type":"integer","minimum":0,"description":"Lines to preserve from the start."}),
    );
    properties.insert(
        "tail_lines".to_owned(),
        json!({"type":"integer","minimum":0,"description":"Lines to preserve from the end."}),
    );
    properties.insert(
        "max_output_bytes".to_owned(),
        json!({"type":"integer","minimum":1,"description":"Maximum output size after transformation."}),
    );
    if name == "fetch_youtube_transcript" {
        properties.insert(
            "lang".to_owned(),
            json!({"type":"string","default":"en","description":"YouTube caption language code."}),
        );
    }
    let mut schema = Map::new();
    schema.insert("type".to_owned(), Value::String("object".to_owned()));
    schema.insert("properties".to_owned(), Value::Object(properties));
    schema.insert("required".to_owned(), json!(["url"]));
    schema
}
