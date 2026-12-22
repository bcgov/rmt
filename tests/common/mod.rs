use serde_json::Value;

/// The compiled service. Follows the package name, so renaming the template keeps it working.
pub const SERVICE: &str = env!(concat!("CARGO_BIN_EXE_", env!("CARGO_PKG_NAME")));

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
    assert_eq!(text("service"), env!("CARGO_PKG_NAME"));
    assert!(!text("target").is_empty(), "{line}");
}
