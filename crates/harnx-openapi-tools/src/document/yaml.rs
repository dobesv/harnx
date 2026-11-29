//! Decode YAML without allocating owned JSON data ahead of its budget.

use std::fmt::Formatter;
use std::iter::from_fn;

use serde::de::{self, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::{Map, Number, Value};

pub(super) fn decode(
    input: &[u8],
    max_bytes: usize,
    max_values: usize,
) -> Result<Value, serde_yaml::Error> {
    let mut budget = Budget {
        text: Remaining::new(max_bytes, "bytes of strings and keys"),
        values: Remaining::new(max_values, "values"),
    };
    Node(&mut budget).deserialize(serde_yaml::Deserializer::from_slice(input))
}

struct Budget {
    text: Remaining,
    values: Remaining,
}

struct Remaining {
    left: usize,
    limit: usize,
    unit: &'static str,
}

impl Remaining {
    fn new(limit: usize, unit: &'static str) -> Self {
        Self {
            left: limit,
            limit,
            unit,
        }
    }

    fn charge<E: de::Error>(&mut self, amount: usize) -> Result<(), E> {
        self.left = self.left.checked_sub(amount).ok_or_else(|| {
            E::custom(format_args!(
                "decoded YAML exceeds the limit of {} {}",
                self.limit, self.unit
            ))
        })?;
        Ok(())
    }

    fn copy_text<E: de::Error>(&mut self, text: &str) -> Result<String, E> {
        self.charge(text.len())?;
        Ok(text.to_owned())
    }
}

struct Node<'a>(&'a mut Budget);

impl<'de> DeserializeSeed<'de> for Node<'_> {
    type Value = Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        // serde_yaml keeps source events and follows aliases when visited.
        // Count each occurrence, including an aliased container, before entering it.
        self.0.values.charge(1)?;
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Node<'_> {
    type Value = Value;

    fn expecting(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str("any valid JSON value")
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<Value, E> {
        // Even escaped or block scalars are borrowed from serde_yaml's events.
        self.0.text.copy_text(text).map(Value::String)
    }

    fn visit_bool<E: de::Error>(self, b: bool) -> Result<Value, E> {
        Ok(Value::Bool(b))
    }

    fn visit_unit<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_none<E: de::Error>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }

    fn visit_i64<E: de::Error>(self, n: i64) -> Result<Value, E> {
        Ok(Value::Number(n.into()))
    }

    fn visit_u64<E: de::Error>(self, n: u64) -> Result<Value, E> {
        Ok(Value::Number(n.into()))
    }

    fn visit_i128<E: de::Error>(self, n: i128) -> Result<Value, E> {
        json_integer(Number::from_i128(n))
    }

    fn visit_u128<E: de::Error>(self, n: u128) -> Result<Value, E> {
        json_integer(Number::from_u128(n))
    }

    fn visit_f64<E: de::Error>(self, n: f64) -> Result<Value, E> {
        Ok(Number::from_f64(n).map_or(Value::Null, Value::Number))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        from_fn(|| seq.next_element_seed(Node(self.0)).transpose())
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        from_fn(|| next_entry(&mut map, self.0).transpose())
            .collect::<Result<Map<_, _>, _>>()
            .map(Value::Object)
    }
}

fn json_integer<E: de::Error>(number: Option<Number>) -> Result<Value, E> {
    number
        .map(Value::Number)
        .ok_or_else(|| E::custom("JSON number out of range"))
}

fn next_entry<'de, A: MapAccess<'de>>(
    map: &mut A,
    budget: &mut Budget,
) -> Result<Option<(String, Value)>, A::Error> {
    let key = map.next_key_seed(Key(&mut budget.text))?;
    key.map(|key| map.next_value_seed(Node(budget)).map(|value| (key, value)))
        .transpose()
}

struct Key<'a>(&'a mut Remaining);

impl<'de> DeserializeSeed<'de> for Key<'_> {
    type Value = String;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<String, D::Error> {
        // Interpret scalar keys as text, including unquoted numbers and aliases.
        deserializer.deserialize_str(self)
    }
}

impl<'de> Visitor<'de> for Key<'_> {
    type Value = String;

    fn expecting(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str("a string key")
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<String, E> {
        self.0.copy_text(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_text_copy_preserves_budget_after_rejection() {
        harnx_core::require_nextest();
        let mut remaining = Remaining::new(2, "bytes of strings and keys");
        let error = remaining.copy_text::<serde_yaml::Error>("éa").unwrap_err();
        assert_eq!(
            error.to_string(),
            "decoded YAML exceeds the limit of 2 bytes of strings and keys"
        );
        assert_eq!(remaining.copy_text::<serde_yaml::Error>("é").unwrap(), "é");
        assert!(remaining.copy_text::<serde_yaml::Error>("a").is_err());
    }

    #[test]
    fn yaml_integer_conversion_rejects_overflow_without_rounding() {
        harnx_core::require_nextest();
        let max =
            json_integer::<serde_yaml::Error>(Number::from_u128(u128::from(u64::MAX))).unwrap();
        assert_eq!(max.as_u64(), Some(u64::MAX));
        assert_eq!(decode(b"18446744073709551615", 0, 1).unwrap(), max);

        // One above u64::MAX and one below i64::MIN exercise both wide visitors.
        for scalar in ["18446744073709551616", "-9223372036854775809"] {
            let error = decode(scalar.as_bytes(), 0, 1).unwrap_err();
            assert!(
                error.to_string().contains("JSON number out of range"),
                "{error}"
            );
        }
    }
}
