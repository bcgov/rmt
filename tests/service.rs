//! The compiled program: what it logs and how it exits.

mod common;

use std::{
    io::{self, BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    process::{Child, Command, Output, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

use common::{SERVICE, log_lines};
use serde_json::Value;

const START_ATTEMPTS: usize = 5;
const START_TIMEOUT: Duration = Duration::from_secs(10);
/// Shorter than `START_TIMEOUT`, so that a silent process on the port does not hide
/// that the service has exited.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
/// Shorter than the default shutdown timeout, so that a test fails if the service waits for it.
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);

/// The service with only the given variables set.
fn service(variables: &[(&str, &str)]) -> Command {
    let mut command = Command::new(SERVICE);
    command.env_clear().envs(variables.iter().copied());
    command
}

fn assert_startup_failure(output: &Output) {
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
}

fn is_port_taken(line: &Value) -> bool {
    line["message"] == "cannot open port"
        && line["error"]
            .as_str()
            .is_some_and(|error| error.contains("in use"))
}

#[test]
fn every_invalid_variable_is_logged_before_a_port_is_opened() {
    // The port is taken, so trying to open it would add a line.
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port().to_string();

    let output = service(&[
        ("HTTP_HOST", "secret-host"),
        ("HTTP_PORT", &port),
        ("LOG_LEVEL", "secret-level"),
    ])
    .output()
    .unwrap();

    assert_startup_failure(&output);
    assert!(!String::from_utf8_lossy(&output.stdout).contains("secret"));
    let lines = log_lines(&output.stdout);
    assert_eq!(lines.len(), 2, "{lines:?}");
    for (line, variable, expected) in [
        (&lines[0], "HTTP_HOST", "must be an IPv4 or IPv6 address"),
        (
            &lines[1],
            "LOG_LEVEL",
            "must be error, warn, info, debug or trace",
        ),
    ] {
        assert_eq!(line["level"], "ERROR");
        assert_eq!(line["message"], "invalid configuration");
        assert_eq!(line["variable"], variable);
        assert_eq!(line["expected"], expected);
    }
}

#[test]
fn a_panic_before_the_service_listens_is_logged() {
    // Tokio panics on this value while its runtime is being built.
    let output = service(&[("TOKIO_WORKER_THREADS", "0")]).output().unwrap();

    assert_eq!(output.status.code(), Some(101), "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    let lines = log_lines(&output.stdout);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["level"], "ERROR");
    assert_eq!(lines[0]["message"], "panic");
    let error = lines[0]["error"].as_str().unwrap();
    assert!(error.contains("TOKIO_WORKER_THREADS"), "{error}");
    assert!(lines[0]["location"].is_string(), "{lines:?}");
    assert!(lines[0].get("request_id").is_none(), "{lines:?}");
    assert!(lines[0].get("correlation_id").is_none(), "{lines:?}");
}

#[test]
fn a_port_that_cannot_be_opened_is_logged() {
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = taken.local_addr().unwrap();

    let output = service(&[("HTTP_PORT", &address.port().to_string())])
        .output()
        .unwrap();

    assert_startup_failure(&output);
    let lines = log_lines(&output.stdout);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["level"], "ERROR");
    assert_eq!(lines[0]["address"], address.to_string());
    assert!(is_port_taken(&lines[0]), "{lines:?}");
}

/// A started service. Stops when dropped, so that a failing test does not leave it running.
struct Running {
    child: Child,
    stdout: Receiver<String>,
    /// Hold it to stop reading `stdout`.
    reading: Arc<Mutex<()>>,
    /// Lines already received from `stdout`.
    read: Vec<String>,
}

impl Running {
    fn start(variables: &[(&str, &str)], port: u16) -> Self {
        let mut child = service(variables)
            .env("HTTP_PORT", port.to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // Read on a thread, because reading a pipe has no timeout.
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (sender, receiver) = mpsc::channel();
        let reading = Arc::new(Mutex::new(()));
        let may_read = Arc::clone(&reading);
        thread::spawn(move || {
            for line in stdout.lines() {
                // Poisoned if a test failed while it held the lock.
                drop(may_read.lock());
                if sender.send(line.unwrap()).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdout: receiver,
            reading,
            read: Vec::new(),
        }
    }

    /// Returns `false` if the service exits first.
    fn wait_until_listening(&mut self) -> bool {
        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            match self
                .stdout
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            {
                Ok(line) => {
                    let listening = line.contains(r#""message":"listening""#);
                    self.read.push(line);
                    if listening {
                        return true;
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return false,
                Err(RecvTimeoutError::Timeout) => panic!("no listening line: {:?}", self.read),
            }
        }
    }

    fn signal(&self, name: &str) {
        let status = Command::new("kill")
            .args(["-s", name, &self.child.id().to_string()])
            .status()
            .unwrap();
        assert!(status.success(), "{status}");
    }

    /// Waits for the line, which must be the next one.
    fn wait_for_line(&mut self, message: &str) {
        let line = self.stdout.recv_timeout(EXIT_TIMEOUT).unwrap();
        assert!(
            line.contains(&format!(r#""message":"{message}""#)),
            "{line}"
        );
        self.read.push(line);
    }

    /// Waits until the service exits by itself. Returns its exit code, which is `None` if a
    /// signal ended it, and its log lines.
    fn wait_for_exit(mut self) -> (Option<i32>, Vec<Value>) {
        let deadline = Instant::now() + EXIT_TIMEOUT;
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "still running: {:?}", self.read);
            thread::sleep(Duration::from_millis(5));
        };
        let (lines, stderr) = self.stop_and_read();
        assert_eq!(stderr, "");
        (status.code(), lines)
    }

    fn stop(&mut self) {
        // Fails only if the service has already exited.
        let _ = self.child.kill();
        self.child.wait().unwrap();
    }

    fn stop_and_read(mut self) -> (Vec<Value>, String) {
        self.stop();
        self.read.extend(self.stdout.iter());
        let mut stderr = String::new();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        (log_lines(self.read.join("\n").as_bytes()), stderr)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop();
    }
}

const GET_ROOT: &str = "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";

/// Sends a request over a real connection, and reads until the service closes it.
fn send(address: SocketAddr, request: &str) -> io::Result<String> {
    let mut stream = TcpStream::connect_timeout(&address, REQUEST_TIMEOUT)?;
    stream.set_read_timeout(Some(REQUEST_TIMEOUT))?;
    stream.write_all(request.as_bytes())?;
    let mut response = String::new();
    stream.read_to_string(&mut response)?;
    Ok(response)
}

/// Waits until the port answers. Returns `None` if the service exits first.
fn first_response(running: &mut Running, address: SocketAddr, request: &str) -> Option<String> {
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        if running.child.try_wait().unwrap().is_some() {
            return None;
        }
        match send(address, request) {
            Ok(response) => return Some(response),
            Err(error) => assert!(Instant::now() < deadline, "no response: {error}"),
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn free_address() -> SocketAddr {
    TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .and_then(|listener| listener.local_addr())
        .unwrap()
}

/// Starts the service on a free port, sends it one request and stops it.
/// Returns its address, the response and its log lines.
///
/// Another process can take the port before the service opens it. Only then, retries.
fn serve_request(variables: &[(&str, &str)], request: &str) -> (SocketAddr, String, Vec<Value>) {
    let logs_listening = !variables
        .iter()
        .any(|(name, value)| *name == "LOG_LEVEL" && ["error", "warn"].contains(value));
    for _ in 0..START_ATTEMPTS {
        let address = free_address();
        let mut running = Running::start(variables, address.port());

        let response = if logs_listening {
            running
                .wait_until_listening()
                .then(|| send(address, request).unwrap())
        } else {
            first_response(&mut running, address, request)
        };
        let (lines, stderr) = running.stop_and_read();

        // Without a listening line, the answer could be from another process that took the
        // port. That process still answers after the service has stopped.
        let answered_by_other = !logs_listening && TcpStream::connect(address).is_ok();
        if answered_by_other || lines.iter().any(is_port_taken) {
            continue;
        }
        let response = response.unwrap_or_else(|| panic!("did not start: {lines:?} {stderr}"));
        assert_eq!(stderr, "");
        return (address, response, lines);
    }
    panic!("no free port after {START_ATTEMPTS} attempts");
}

/// Serves one `GET /`, which must succeed.
fn serve_one_request(variables: &[(&str, &str)]) -> (SocketAddr, Vec<Value>) {
    let (address, response, lines) = serve_request(variables, GET_ROOT);
    assert!(response.starts_with("HTTP/1.1 200 OK\r\n"), "{response}");
    assert!(response.ends_with("\r\n\r\nHello, world!"), "{response}");
    (address, lines)
}

fn assert_listening_and_request_lines(address: SocketAddr, lines: &[Value]) {
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0]["level"], "INFO");
    assert_eq!(lines[0]["message"], "listening");
    assert_eq!(lines[0]["address"], address.to_string());
    assert_eq!(lines[1]["level"], "INFO");
    assert_eq!(lines[1]["message"], "request");
}

#[test]
fn a_normal_start_logs_the_listening_address_and_the_request() {
    let (address, lines) = serve_one_request(&[]);

    assert_listening_and_request_lines(address, &lines);
}

#[test]
fn the_request_body_limit_is_read_from_its_variable() {
    let request =
        "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 17\r\n\r\n";

    let (_, response, _) = serve_request(&[("HTTP_REQUEST_BODY_LIMIT_BYTES", "16")], request);

    assert!(response.starts_with("HTTP/1.1 413 "), "{response}");
}

/// Covers lines from libraries, although none logs one for these requests today. The tests in
/// `src/main.rs` cover a line from Axum, and a 500, which no route of the program returns.
#[test]
fn query_headers_and_body_are_not_logged_at_the_most_verbose_level() {
    let body = "body-marker";
    for (method, path, limit, status) in [
        ("GET", "/", "16", 200),
        ("GET", "/unknown", "16", 404),
        ("POST", "/", "16", 405),
        ("GET", "/", "4", 413),
    ] {
        let request = format!(
            "{method} {path}?token=query-marker HTTP/1.1\r\nHost: localhost\r\n\
             Connection: close\r\nAuthorization: header-marker\r\n\
             Content-Length: {}\r\n\r\n{body}",
            body.len()
        );

        let (_, response, lines) = serve_request(
            &[
                ("LOG_LEVEL", "trace"),
                ("HTTP_REQUEST_BODY_LIMIT_BYTES", limit),
            ],
            &request,
        );

        assert!(
            response.starts_with(&format!("HTTP/1.1 {status} ")),
            "{response}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line["message"] == "request" && line["status"] == status),
            "{lines:?}"
        );
        for line in lines {
            assert!(!line.to_string().contains("marker"), "{line}");
        }
    }
}

#[test]
fn log_level_hides_less_severe_lines() {
    for level in ["error", "warn"] {
        let (_, lines) = serve_one_request(&[("LOG_LEVEL", level)]);

        assert!(lines.is_empty(), "{level}: {lines:?}");
    }
}

#[test]
fn rust_log_has_no_effect() {
    for value in ["trace", "off"] {
        let (address, lines) = serve_one_request(&[("RUST_LOG", value)]);

        assert_listening_and_request_lines(address, &lines);
    }
}

/// Starts the service on a free port and waits until it listens.
///
/// Another process can take the port before the service opens it. Only then, retries.
fn start(variables: &[(&str, &str)]) -> (SocketAddr, Running) {
    for _ in 0..START_ATTEMPTS {
        let address = free_address();
        let mut running = Running::start(variables, address.port());
        if running.wait_until_listening() {
            return (address, running);
        }
        let (lines, stderr) = running.stop_and_read();
        assert!(
            lines.iter().any(is_port_taken),
            "did not start: {lines:?} {stderr}"
        );
    }
    panic!("no free port after {START_ATTEMPTS} attempts");
}

fn messages(lines: &[Value]) -> Vec<&str> {
    lines
        .iter()
        .map(|line| line["message"].as_str().unwrap())
        .collect()
}

#[test]
fn a_signal_sent_as_soon_as_the_service_listens_stops_it() {
    for (name, signal) in [("TERM", "SIGTERM"), ("INT", "SIGINT")] {
        let (_, running) = start(&[]);

        running.signal(name);

        let (code, lines) = running.wait_for_exit();
        assert_eq!(code, Some(0), "{lines:?}");
        assert_eq!(messages(&lines), ["listening", "shutting down", "stopped"]);
        assert_eq!(lines[1]["level"], "INFO");
        assert_eq!(lines[1]["signal"], signal);
        assert_eq!(lines[2]["level"], "INFO");
    }
}

/// Opens a connection that stays busy, because the headers of its first request are not complete.
fn send_unfinished_request(address: SocketAddr) -> TcpStream {
    let mut unfinished = TcpStream::connect(address).unwrap();
    unfinished.write_all(b"GET / HTTP/1.1\r\n").unwrap();
    // The service accepts connections in order, so this response shows that it has the first one.
    // Another worker may still be about to read from it.
    send(address, GET_ROOT).unwrap();
    thread::sleep(Duration::from_millis(50));
    unfinished
}

#[test]
fn the_shutdown_timeout_is_read_from_its_variable_and_cuts_off_connections() {
    let (address, running) = start(&[("HTTP_SHUTDOWN_TIMEOUT_MS", "200")]);
    let _unfinished = send_unfinished_request(address);

    let started = Instant::now();
    running.signal("TERM");

    let (code, lines) = running.wait_for_exit();
    assert!(started.elapsed() >= Duration::from_millis(200));
    assert_eq!(code, Some(1), "{lines:?}");
    assert_eq!(
        messages(&lines),
        [
            "listening",
            "request",
            "shutting down",
            "shutdown timed out"
        ]
    );
    assert_eq!(lines[3]["level"], "WARN");
    assert_eq!(lines[3]["connections"], 1);
}

#[test]
fn a_second_signal_of_either_kind_stops_the_service_immediately() {
    for (name, signal) in [("TERM", "SIGTERM"), ("INT", "SIGINT")] {
        let (address, mut running) = start(&[]);
        let _unfinished = send_unfinished_request(address);
        running.wait_for_line("request");

        running.signal("TERM");
        running.wait_for_line("shutting down");
        running.signal(name);

        let (code, lines) = running.wait_for_exit();
        assert_eq!(code, Some(1), "{lines:?}");
        assert_eq!(
            messages(&lines),
            [
                "listening",
                "request",
                "shutting down",
                "shutdown interrupted"
            ]
        );
        assert_eq!(lines[3]["level"], "WARN");
        assert_eq!(lines[3]["signal"], signal);
        assert_eq!(lines[3]["connections"], 1);
    }
}

#[test]
fn the_shutdown_delay_is_read_from_its_variable_and_keeps_the_port_open() {
    let (address, mut running) = start(&[("HTTP_SHUTDOWN_DELAY_MS", "1000")]);

    let started = Instant::now();
    running.signal("TERM");
    running.wait_for_line("shutting down");
    let greeting = send(address, GET_ROOT).unwrap();
    let ready = send(address, "GET /readyz HTTP/1.1\r\nHost: localhost\r\n\r\n").unwrap();

    assert!(greeting.starts_with("HTTP/1.1 200 "), "{greeting}");
    assert!(ready.starts_with("HTTP/1.1 503 "), "{ready}");
    let (code, lines) = running.wait_for_exit();
    assert!(started.elapsed() >= Duration::from_millis(1000));
    assert_eq!(code, Some(0), "{lines:?}");
    assert_eq!(
        messages(&lines),
        [
            "listening",
            "shutting down",
            "request",
            "request",
            "stopped"
        ]
    );
    assert_eq!(lines[3]["status"], 503);
    assert_eq!(lines[3]["level"], "INFO");
}

#[test]
fn a_second_signal_during_the_shutdown_delay_stops_the_service_immediately() {
    for (name, signal) in [("TERM", "SIGTERM"), ("INT", "SIGINT")] {
        let (_, mut running) = start(&[("HTTP_SHUTDOWN_DELAY_MS", "60000")]);
        running.signal("TERM");
        running.wait_for_line("shutting down");

        running.signal(name);

        let (code, lines) = running.wait_for_exit();
        assert_eq!(code, Some(1), "{lines:?}");
        assert_eq!(
            messages(&lines),
            ["listening", "shutting down", "shutdown interrupted"]
        );
        assert_eq!(lines[2]["level"], "WARN");
        assert_eq!(lines[2]["signal"], signal);
        assert_eq!(lines[2]["connections"], 0);
    }
}

/// Sends requests until the service cannot log one, because the pipe is full.
fn fill_stdout(address: SocketAddr) {
    let path = "x".repeat(8 * 1024);
    let request = format!("GET /{path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    for _ in 0..1000 {
        let mut connection = TcpStream::connect(address).unwrap();
        connection
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        connection.write_all(request.as_bytes()).unwrap();
        if connection.read(&mut [0]).is_err() {
            return;
        }
    }
    panic!("stdout is not full");
}

#[test]
fn a_stalled_stdout_does_not_delay_the_exit() {
    for (timeout, second_signal) in [("300", false), ("60000", true)] {
        let (address, mut running) = start(&[("HTTP_SHUTDOWN_TIMEOUT_MS", timeout)]);
        let reading = Arc::clone(&running.reading);
        let stalled = reading.lock().unwrap();
        fill_stdout(address);

        running.signal("TERM");
        thread::sleep(Duration::from_millis(100));
        assert!(TcpStream::connect(address).is_err());
        if second_signal {
            running.signal("INT");
        }

        let deadline = Instant::now() + Duration::from_secs(2);
        let status = loop {
            if let Some(status) = running.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "still running");
            thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(status.code(), Some(1));
        drop(stalled);
    }
}
