//! The container image and the Compose file: what only packaging can break. Reached through the
//! `docker` command, the published port, stdout and the exit code.

// Not through `common`, whose other helpers would give unused code warnings here.
#[path = "common/http.rs"]
mod http;
#[path = "common/log_lines.rs"]
mod log_lines;

use std::{
    env, fs,
    net::{Ipv4Addr, SocketAddr, TcpListener},
    path::{Path, PathBuf},
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

use http::{GET_ROOT, assert_greeting, send};
use log_lines::log_lines;
use uuid::Uuid;

const START_TIMEOUT: Duration = Duration::from_secs(30);

fn docker(arguments: &[&str]) -> Output {
    let output = Command::new("docker").args(arguments).output().unwrap();
    assert!(output.status.success(), "docker {arguments:?}: {output:?}");
    output
}

fn docker_text(arguments: &[&str]) -> String {
    let text = String::from_utf8(docker(arguments).stdout).unwrap();
    text.trim().to_owned()
}

/// The image under test.
fn image() -> String {
    env::var("IMAGE").expect("IMAGE is not set: run make test-integration")
}

/// Unique, so that tests can run next to each other and to a developer's own containers.
fn unique_name() -> String {
    format!("{}-test-{}", env!("CARGO_PKG_NAME"), Uuid::now_v7()).to_lowercase()
}

fn wait_until_listening(container: &str) {
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        let logs = docker(&["logs", container]);
        if String::from_utf8_lossy(&logs.stdout).contains(r#""message":"listening""#) {
            return;
        }
        assert!(Instant::now() < deadline, "not listening: {logs:?}");
        thread::sleep(Duration::from_millis(50));
    }
}

/// A container of the image. Removed when dropped, so that a failing test does not leave it.
struct Container {
    name: String,
}

impl Container {
    /// Starts the image with a published port, and waits until the service listens.
    fn start(options: &[&str]) -> Self {
        let image = image();
        // Exists before the container does, because `docker run` can fail after creating it.
        let container = Self {
            name: unique_name(),
        };
        // Docker chooses a free port on the host.
        let mut arguments = vec!["run", "--detach", "--name", &container.name];
        arguments.extend(["--publish", "127.0.0.1::8080"]);
        arguments.extend(options);
        arguments.push(&image);
        docker(&arguments);
        wait_until_listening(&container.name);
        container
    }

    fn inspect(&self, format: &str) -> String {
        docker_text(&["inspect", "--format", format, &self.name])
    }

    fn address(&self) -> SocketAddr {
        docker_text(&["port", &self.name, "8080/tcp"])
            .parse()
            .unwrap()
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        // Fails only if the container was never created.
        let _ = Command::new("docker")
            .args(["rm", "--force", "--volumes", &self.name])
            .output();
    }
}

/// The Compose file, started as `make up` does but as a project of its own. Removed when dropped.
struct Compose {
    project: String,
    env_file: PathBuf,
    /// The ID of the service's container. Empty until it is running.
    container: String,
}

impl Compose {
    /// Starts the Compose file with settings from an env file, and waits until the service listens.
    fn start(settings: &str) -> Self {
        let project = unique_name();
        let env_file = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{project}.env"));
        fs::write(&env_file, settings).unwrap();
        let mut compose = Self {
            project,
            env_file,
            container: String::new(),
        };
        let output = compose.run(&["up", "--detach", "--wait", "service"]);
        assert!(output.status.success(), "{output:?}");
        // Not by name, because Compose has more than one way to build it.
        let output = compose.run(&["ps", "--quiet", "service"]);
        assert!(output.status.success(), "{output:?}");
        String::from_utf8(output.stdout)
            .unwrap()
            .trim()
            .clone_into(&mut compose.container);
        wait_until_listening(&compose.container);
        compose
    }

    /// The values that the service's container has for a variable.
    fn values_of(&self, name: &str) -> Vec<String> {
        let format = "{{range .Config.Env}}{{println .}}{{end}}";
        docker_text(&["inspect", "--format", format, &self.container])
            .lines()
            .filter_map(|line| line.strip_prefix(name)?.strip_prefix('='))
            .map(str::to_owned)
            .collect()
    }

    /// Uses the script that `make up` uses.
    fn run(&self, arguments: &[&str]) -> Output {
        let mut command = Command::new("sh");
        // Settings in the developer's shell would reach the container too.
        for (name, _) in env::vars_os() {
            let name_text = name.to_string_lossy();
            if name_text.starts_with("HTTP_") || name_text.starts_with("OTEL_") {
                command.env_remove(name);
            }
        }
        command
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .arg("scripts/compose.sh")
            .arg(&self.env_file)
            .arg(&self.project)
            .args(arguments)
            .env("IMAGE", image())
            .output()
            .unwrap()
    }
}

impl Drop for Compose {
    fn drop(&mut self) {
        let _ = self.run(&["down", "--volumes"]);
        let _ = fs::remove_file(&self.env_file);
    }
}

#[test]
#[ignore = "needs the container image: run make test-integration"]
fn the_image_serves_the_greeting_with_only_a_published_port() {
    let container = Container::start(&[]);

    assert_greeting(&send(container.address(), GET_ROOT).unwrap());
}

#[test]
#[ignore = "needs the container image: run make test-integration"]
fn the_container_runs_as_a_non_root_user_with_a_numeric_id() {
    let container = Container::start(&[]);

    // Kubernetes can enforce `runAsNonRoot` only if the image states a number.
    let user = container.inspect("{{.Config.User}}");
    let id = user.split(':').next().unwrap();
    assert!(id.parse::<u32>().is_ok_and(|id| id != 0), "{user:?}");
}

#[test]
#[ignore = "needs the container image: run make test-integration"]
fn the_container_serves_requests_under_strict_security_settings() {
    let container = Container::start(&[
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt=no-new-privileges",
    ]);

    assert_greeting(&send(container.address(), GET_ROOT).unwrap());
}

#[test]
#[ignore = "needs the container image: run make test-integration"]
fn docker_stop_shuts_the_service_down_gracefully() {
    let container = Container::start(&[]);

    docker(&["stop", &container.name]);

    let logs = docker(&["logs", &container.name]);
    assert!(logs.stderr.is_empty(), "{logs:?}");
    let lines = log_lines(&logs.stdout);
    let messages: Vec<_> = lines.iter().map(|line| &line["message"]).collect();
    assert_eq!(messages, ["listening", "shutting down", "stopped"]);
    assert_eq!(container.inspect("{{.State.ExitCode}}"), "0");
}

/// A port that is free on the host. Compose uses the same one in the container, so Docker cannot
/// choose it.
fn free_port() -> u16 {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[test]
#[ignore = "needs the container image: run make test-integration"]
fn the_compose_file_publishes_the_service_even_if_the_settings_name_a_local_host() {
    let port = free_port();

    // The last two are not settings of the service, so they must not reach Docker.
    let _compose = Compose::start(&format!(
        "HTTP_HOST=127.0.0.1\nHTTP_PORT={port}\nLOG_LEVEL=info\n\
         DOCKER_CONFIG=/nonexistent\nDOCKER_HOST=unix:///nonexistent.sock\n"
    ));

    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    assert_greeting(&send(address, GET_ROOT).unwrap());
}

#[test]
#[ignore = "needs the container image: run make test-integration"]
fn the_compose_file_replaces_a_set_endpoint_with_the_local_collectors_address() {
    // The collector is not running, and the service starts without it.
    let compose = Compose::start(&format!(
        "HTTP_PORT={}\nOTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4318\n",
        free_port()
    ));

    assert_eq!(
        compose.values_of("OTEL_EXPORTER_OTLP_ENDPOINT"),
        ["http://collector:4318"]
    );
}

#[test]
#[ignore = "needs the container image: run make test-integration"]
fn the_compose_file_passes_no_endpoint_if_none_is_set() {
    let compose = Compose::start(&format!("HTTP_PORT={}\n", free_port()));

    assert!(compose.values_of("OTEL_EXPORTER_OTLP_ENDPOINT").is_empty());
}
