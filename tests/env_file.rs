//! `scripts/with-env.sh`, which `make run` and `make up` use to load `.env`.

mod common;

use std::{
    fs,
    path::{Path, PathBuf},
    process::{Command, Output},
};

use common::{SERVICE, log_lines};

/// Writes an env file for one test. `test` must be unique, because tests run in parallel.
fn env_file(test: &str, content: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{test}.env"));
    fs::write(&path, content).unwrap();
    path
}

/// Runs `command` through the script, with `HTTP_PORT=9000` already set in the shell.
fn run(file: &Path, command: &[&str]) -> Output {
    Command::new("sh")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/with-env.sh"))
        .arg(file)
        .args(command)
        .env_remove("HTTP_HOST")
        .env_remove("LOG_LEVEL")
        .env("HTTP_PORT", "9000")
        .output()
        .unwrap()
}

/// The value of `HTTP_PORT` that a command receives.
fn port(file: &Path) -> String {
    let output = run(file, &["sh", "-c", r#"printf %s "$HTTP_PORT""#]);
    assert!(output.status.success(), "{output:?}");
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn missing_file_keeps_shell_values() {
    let file = Path::new(env!("CARGO_TARGET_TMPDIR")).join("does-not-exist.env");

    assert_eq!(port(&file), "9000");
}

#[test]
fn file_overrides_shell_and_last_line_wins() {
    let file = env_file("override", "# comment\n\nHTTP_PORT=9100\nHTTP_PORT=9200");

    assert_eq!(port(&file), "9200");
}

#[test]
fn values_are_literal() {
    for (index, value) in [
        "",
        " 9100",
        "9100 ",
        "9100\t",
        "9100\r",
        "\"9100\"",
        "$HOME",
        "$(echo 1)",
        "`echo 1`",
        r"91\00",
        "a=b",
        "9100 # note",
        "1; echo 2",
        "*",
    ]
    .into_iter()
    .enumerate()
    {
        let file = env_file(&format!("literal-{index}"), &format!("HTTP_PORT={value}\n"));

        assert_eq!(port(&file), value);
    }
}

#[test]
fn service_rejects_padded_values() {
    for (test, value) in [("leading", " 9100"), ("trailing", "9100 ")] {
        let file = env_file(test, &format!("HTTP_PORT={value}\n"));

        // An unusable host stops the service even if the port is wrongly accepted.
        let output = run(&file, &["env", "HTTP_HOST=192.0.2.1", SERVICE]);

        assert_eq!(output.status.code(), Some(1), "{value:?}");
        assert!(output.stderr.is_empty(), "{output:?}");
        let lines = log_lines(&output.stdout);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["variable"], "HTTP_PORT");
    }
}

#[test]
fn malformed_lines_stop_the_command_without_showing_content() {
    for (index, line) in [
        "secret",
        "=secret",
        " HTTP_PORT=secret",
        "HTTP_PORT =secret",
        "export HTTP_PORT=secret",
        "HTTP-PORT=secret",
        "1PORT=secret",
        "http_port=secret",
    ]
    .into_iter()
    .enumerate()
    {
        let file = env_file(
            &format!("malformed-{index}"),
            &format!("# comment\n{line}\n"),
        );

        let output = run(&file, &["echo", "started"]);

        assert_eq!(output.status.code(), Some(1), "{line:?}");
        assert!(output.stdout.is_empty(), "{line:?}");
        assert_eq!(
            String::from_utf8(output.stderr).unwrap(),
            format!(
                "{}: line 2: must be a comment or NAME=value, with NAME in upper case\n",
                file.display()
            )
        );
    }
}

#[test]
fn only_the_named_variables_are_loaded_but_every_line_is_checked() {
    let load = |test: &str, content: &str| {
        Command::new("sh")
            .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/with-env.sh"))
            .args(["--only", "HTTP_PORT LOG_LEVEL"])
            .arg(env_file(test, content))
            .args(["sh", "-c", r#"printf %s "$HTTP_PORT,$DOCKER_HOST,$PORT""#])
            .env("HTTP_PORT", "9000")
            .env("DOCKER_HOST", "shell")
            .env("PORT", "shell")
            .output()
            .unwrap()
    };

    // PORT is only part of a name in the list.
    let output = load("only", "DOCKER_HOST=file\nPORT=file\nHTTP_PORT= $HOME\n");
    assert_eq!(output.stdout, b" $HOME,shell,shell", "{output:?}");

    let output = load("only-malformed", "docker_host=file\n");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
}
