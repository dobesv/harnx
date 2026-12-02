use super::*;

const LABELS: NameValueLabels = NameValueLabels {
    list: "things",
    item: "thing",
};

/// Keeps entries in order and rejects exact duplicate names.
#[derive(Debug, Default, PartialEq)]
struct Pairs(Vec<(String, String)>);

impl NameValueCollector for Pairs {
    fn push(&mut self, name: String, value: String) -> Result<(), String> {
        if self.0.iter().any(|(seen, _)| *seen == name) {
            return Err(format!("duplicate thing `{name}`"));
        }
        self.0.push((name, value));
        Ok(())
    }
}

fn read(input: Value) -> Result<Option<Pairs>, String> {
    deserialize_name_value_list::<_, Pairs>(input, LABELS).map_err(|error| error.to_string())
}

fn pairs(entries: &[(&str, &str)]) -> Option<Pairs> {
    Some(Pairs(
        entries
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
    ))
}

#[test]
fn reads_list_and_legacy_map_in_order() {
    let list = json!([{"name": "A", "value": "1"}, {"name": "B", "value": "2"}]);
    assert_eq!(read(list).unwrap(), pairs(&[("A", "1"), ("B", "2")]));
    assert_eq!(read(json!({"A": "1"})).unwrap(), pairs(&[("A", "1")]));
    assert_eq!(read(json!([])).unwrap(), pairs(&[]));
}

#[test]
fn null_reads_as_none() {
    assert_eq!(read(Value::Null).unwrap(), None);
}

#[test]
fn collector_rejects_duplicates() {
    let list = json!([{"name": "A", "value": "1"}, {"name": "A", "value": "2"}]);
    assert_eq!(read(list).unwrap_err(), "duplicate thing `A`");
}

#[test]
fn malformed_entries_name_the_position_without_values() {
    for entry in [
        json!(["A", "secret-1"]),
        json!({"name": "A", "value": 7}),
        json!({"name": "A", "value": "secret-1", "extra": true}),
        json!({"name": "A"}),
        json!("A=secret-1"),
    ] {
        let error = read(json!([{"name": "OK", "value": "x"}, entry])).unwrap_err();
        assert_eq!(
            error,
            "things entry 1 must be an object with exactly string `name` and `value`"
        );
    }
}

#[test]
fn bare_string_and_non_string_map_values_are_rejected_without_echo() {
    let error = read(json!("TOKEN=secret-1")).unwrap_err();
    assert!(error.contains("things must be a list"), "{error}");
    assert!(!error.contains("secret-1"), "{error}");
    let error = read(json!({"TOKEN": ["secret-1"]})).unwrap_err();
    assert_eq!(error, "thing `TOKEN` must be a string");
}

#[test]
fn scalars_are_rejected_by_kind_without_echo() {
    for (input, kind) in [
        (json!(123456789), "number"),
        (json!(-123456789), "number"),
        (json!(1234.5678), "number"),
        (json!(true), "boolean"),
    ] {
        let error = read(input.clone()).unwrap_err();
        assert_eq!(
            error,
            format!("invalid type: {kind}, expected a list of {{name, value}} string entries")
        );
        assert!(!error.contains(&input.to_string()), "{error}");
    }
}

#[test]
fn list_entry_accepts_only_name_value_objects() {
    let entry = json!({"name": "A", "value": "1"});
    assert_eq!(
        list_entry(LABELS, 0, entry).unwrap(),
        ("A".to_owned(), "1".to_owned())
    );
    let error = list_entry(LABELS, 3, json!(["A", "secret-1"])).unwrap_err();
    assert_eq!(
        error,
        "things entry 3 must be an object with exactly string `name` and `value`"
    );
}

#[test]
fn map_value_requires_a_string() {
    assert_eq!(map_value(LABELS, "A", json!("1")).unwrap(), "1");
    let error = map_value(LABELS, "A", json!({"secret": "secret-1"})).unwrap_err();
    assert_eq!(error, "thing `A` must be a string");
}

#[test]
fn item_schema_is_closed() {
    let schema = name_value_item_schema("Name.", "Value.");
    assert_eq!(schema["required"], json!(["name", "value"]));
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"]["name"]["description"], "Name.");
    assert_eq!(schema["properties"]["value"]["type"], "string");
}
