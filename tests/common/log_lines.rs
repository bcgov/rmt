use serde_json::Value;

/// Parses the service's stdout, checking what every log line has in common.
pub fn log_lines(stdout: &[u8]) -> Vec<Value> {
    std::str::from_utf8(stdout)
        .unwrap()
        .lines()
        .map(|line| {
            let value: Value = serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("not JSON: {error}: {line}"));
            assert_common_fields(&value);
            value
        })
        .collect()
}

fn assert_common_fields(line: &Value) {
    let fields = line.as_object().expect("line should be an object");
    assert!(
        !fields
            .values()
            .any(|value| value.is_object() || value.is_array()),
        "not flat: {line}"
    );

    let text = |name: &str| {
        line[name]
            .as_str()
            .unwrap_or_else(|| panic!("no {name}: {line}"))
    };
    let timestamp_shape = text("timestamp").replace(|c: char| c.is_ascii_digit(), "0");
    assert_eq!(timestamp_shape, "0000-00-00T00:00:00.000000Z");
    assert!(
        ["ERROR", "WARN", "INFO", "DEBUG", "TRACE"].contains(&text("level")),
        "{line}"
    );
    assert!(!text("message").is_empty(), "{line}");
    assert_eq!(text("service_name"), env!("CARGO_PKG_NAME"));
    assert_eq!(text("service_version"), env!("CARGO_PKG_VERSION"));
    assert!(!text("logger").is_empty(), "{line}");
    // Replaced by `service_name` and `logger`, which are not written alongside them.
    assert!(!fields.contains_key("service"), "{line}");
    assert!(!fields.contains_key("target"), "{line}");
    // A field that does not apply is absent.
    assert!(!fields.values().any(Value::is_null), "{line}");
}
