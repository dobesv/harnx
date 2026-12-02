//! Tool arguments given as a list of `{name, value}` entries, such as bash
//! `env` and fetch `headers`.
//!
//! A free-form map can't be expressed in OpenAI strict mode, so these
//! arguments declare a closed name/value list. The older `{name: value}` map
//! is still read, because user middleware and recorded calls send it. Each
//! tool supplies a [`NameValueCollector`] with its own duplicate rule.
//!
//! Errors never contain a value, only an entry position or a name, since the
//! values are often credentials.

use std::fmt;
use std::marker::PhantomData;

use serde::de::{self, Deserializer, MapAccess, SeqAccess, Unexpected, Visitor};
use serde_json::{json, Value};

/// How an argument is named in error messages.
#[derive(Debug, Clone, Copy)]
pub struct NameValueLabels {
    /// The argument name, for example `headers`.
    pub list: &'static str,
    /// One entry's noun, for example `header`.
    pub item: &'static str,
}

/// Accumulates entries and decides what counts as a duplicate name.
pub trait NameValueCollector: Default {
    /// Add one entry, or explain why it's rejected. The message must not
    /// contain `value`.
    fn push(&mut self, name: String, value: String) -> Result<(), String>;
}

/// The closed `{name, value}` item schema, with per-field descriptions.
pub fn name_value_item_schema(name_description: &str, value_description: &str) -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": {"type": "string", "description": name_description},
            "value": {"type": "string", "description": value_description}
        },
        "required": ["name", "value"],
        "additionalProperties": false
    })
}

/// Read a name/value argument from either the declared list of `{name,
/// value}` entries or the legacy `{name: value}` map. Null gives `None`.
pub fn deserialize_name_value_list<'de, D, C>(
    deserializer: D,
    labels: NameValueLabels,
) -> Result<Option<C>, D::Error>
where
    D: Deserializer<'de>,
    C: NameValueCollector,
{
    deserializer.deserialize_option(NameValueVisitor::<C> {
        labels,
        collector: PhantomData,
    })
}

/// One list entry as `(name, value)`. Only a `{name, value}` object of
/// strings is accepted: serde's derived tuple form would also take a
/// positional `["name", "value"]` pair, which the schema doesn't allow.
fn list_entry(
    labels: NameValueLabels,
    position: usize,
    entry: Value,
) -> Result<(String, String), String> {
    if let Value::Object(mut fields) = entry {
        if fields.len() == 2 {
            if let (Some(Value::String(name)), Some(Value::String(value))) =
                (fields.remove("name"), fields.remove("value"))
            {
                return Ok((name, value));
            }
        }
    }
    Err(format!(
        "{} entry {position} must be an object with exactly string `name` and `value`",
        labels.list
    ))
}

/// A legacy map value, which must be a string.
fn map_value(labels: NameValueLabels, name: &str, value: Value) -> Result<String, String> {
    match value {
        Value::String(value) => Ok(value),
        _ => Err(format!("{} `{name}` must be a string", labels.item)),
    }
}

struct NameValueVisitor<C> {
    labels: NameValueLabels,
    collector: PhantomData<C>,
}

impl<'de, C: NameValueCollector> Visitor<'de> for NameValueVisitor<C> {
    type Value = Option<C>;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a list of {name, value} string entries")
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    // A bare string such as `"TOKEN=secret"` is rejected without echoing it.
    fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
        Err(E::custom(format_args!(
            "{} must be a list of {{name, value}} entries, not a string",
            self.labels.list
        )))
    }

    // Scalars are rejected by kind only. serde's default handlers would put
    // the value itself into the `invalid type` message.
    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Err(E::invalid_type(Unexpected::Other("boolean"), &self))
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Err(E::invalid_type(Unexpected::Other("number"), &self))
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Err(E::invalid_type(Unexpected::Other("number"), &self))
    }

    fn visit_i128<E: de::Error>(self, _: i128) -> Result<Self::Value, E> {
        Err(E::invalid_type(Unexpected::Other("number"), &self))
    }

    fn visit_u128<E: de::Error>(self, _: u128) -> Result<Self::Value, E> {
        Err(E::invalid_type(Unexpected::Other("number"), &self))
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Err(E::invalid_type(Unexpected::Other("number"), &self))
    }

    fn visit_bytes<E: de::Error>(self, _: &[u8]) -> Result<Self::Value, E> {
        Err(E::invalid_type(Unexpected::Other("bytes"), &self))
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut collector = C::default();
        let mut position = 0;
        while let Some(entry) = seq.next_element::<Value>()? {
            let (name, value) =
                list_entry(self.labels, position, entry).map_err(de::Error::custom)?;
            collector.push(name, value).map_err(de::Error::custom)?;
            position += 1;
        }
        Ok(Some(collector))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut collector = C::default();
        while let Some((name, value)) = map.next_entry::<String, Value>()? {
            let value = map_value(self.labels, &name, value).map_err(de::Error::custom)?;
            collector.push(name, value).map_err(de::Error::custom)?;
        }
        Ok(Some(collector))
    }
}

#[cfg(test)]
mod tests;
