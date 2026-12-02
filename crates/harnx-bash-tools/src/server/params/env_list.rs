//! `env` on `exec` and `spawn`: a list of `{name, value}` entries.
//!
//! The list format, legacy map support and value-free errors are shared with
//! fetch `headers` in `harnx_toolset_server::name_value`. Env names are
//! case-sensitive, so only an exact repeat is a duplicate.

use std::collections::HashMap;

use harnx_toolset_server::name_value::{
    deserialize_name_value_list, name_value_item_schema, NameValueCollector, NameValueLabels,
};
use rmcp::schemars::Schema;
use serde::Deserializer;

const LABELS: NameValueLabels = NameValueLabels {
    list: "env",
    item: "env",
};

/// The declared `env` schema shared by `exec` and `spawn`.
pub(super) fn env_schema() -> Schema {
    rmcp::schemars::json_schema!({
        "type": ["array", "null"],
        "items": name_value_item_schema("Variable name.", "Variable value.")
    })
}

#[derive(Default)]
struct EnvCollector(HashMap<String, String>);

impl NameValueCollector for EnvCollector {
    fn push(&mut self, name: String, value: String) -> Result<(), String> {
        if self.0.contains_key(&name) {
            return Err(format!("duplicate env name `{name}`"));
        }
        self.0.insert(name, value);
        Ok(())
    }
}

/// Read `env` from either the declared list of `{name, value}` entries or the
/// legacy `{NAME: value}` map. Null means no extra variables. A name given
/// twice fails in both forms instead of the later value silently winning.
/// Name syntax is checked later, by `validate_extra_env`.
pub(crate) fn deserialize_env<'de, D>(
    deserializer: D,
) -> Result<Option<HashMap<String, String>>, D::Error>
where
    D: Deserializer<'de>,
{
    let env = deserialize_name_value_list::<_, EnvCollector>(deserializer, LABELS)?;
    Ok(env.map(|EnvCollector(env)| env))
}
