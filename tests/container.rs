//! The container image: what only packaging can break. Reached through the `docker` command, the
//! published port, stdout and the exit code.

// Not through `common`, whose other helpers would give unused code warnings here.
#[path = "common/http.rs"]
mod http;
#[path = "common/log_lines.rs"]
mod log_lines;

use std::{
    env,
    net::SocketAddr,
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

/// A container of the image. Removed when dropped, so that a failing test does not leave it.
struct Container {
    name: String,
}

impl Container {
    /// Starts the image with a published port, and waits until the service listens.
    fn start(options: &[&str]) -> Self {
        let image = env::var("IMAGE").expect("IMAGE is not set: run make test-integration");
        // Exists before the container does, because `docker run` can fail after creating it.
        let container = Self {
            name: format!("{}-test-{}", env!("CARGO_PKG_NAME"), Uuid::now_v7()),
        };
        // Docker chooses a free port on the host.
        let mut arguments = vec!["run", "--detach", "--name", &container.name];
        arguments.extend(["--publish", "127.0.0.1::8080"]);
        arguments.extend(options);
        arguments.push(&image);
        docker(&arguments);
        container.wait_until_listening();
        container
    }

    fn wait_until_listening(&self) {
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            let logs = docker(&["logs", &self.name]);
            if String::from_utf8_lossy(&logs.stdout).contains(r#""message":"listening""#) {
                return;
            }
            assert!(Instant::now() < deadline, "not listening: {logs:?}");
            thread::sleep(Duration::from_millis(50));
        }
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
