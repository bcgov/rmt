//! The compiled program: what it logs and how it exits.

mod common;
// Not in `common`, because its other users would get unused code warnings.
#[path = "common/collector.rs"]
mod collector;
#[path = "common/http.rs"]
mod http;

use std::{
    fs::{self, File},
    io::{BufRead, BufReader, PipeReader, PipeWriter, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::Path,
    process::{Child, Command, ExitStatus, Output, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};

use collector::{Collector, attribute};
use common::{SERVICE, log_lines};
use http::{GET_ROOT, assert_greeting, send};
use opentelemetry_proto::tonic::metrics::v1::{AggregationTemporality, metric};
use opentelemetry_proto::tonic::trace::v1::span::SpanKind;
use serde_json::Value;
use uuid::Uuid;

const START_ATTEMPTS: usize = 5;
const START_TIMEOUT: Duration = Duration::from_secs(10);
/// Shorter than the default shutdown timeout, so that a test fails if the service waits for it.
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);

/// A stack too large to allocate, so that no thread can start, as when the process may not have
/// more threads.
const NO_THREADS: (&str, &str) = ("RUST_MIN_STACK", "1000000000000000");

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

#[cfg(target_os = "linux")]
#[test]
fn a_log_writer_that_cannot_start_is_logged() {
    let output = service(&[NO_THREADS]).output().unwrap();

    assert_startup_failure(&output);
    let lines = log_lines(&output.stdout);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["level"], "ERROR");
    assert_eq!(lines[0]["message"], "cannot start log writer");
    assert!(lines[0]["error"].is_string(), "{lines:?}");
}

#[cfg(target_os = "linux")]
#[test]
fn invalid_variables_are_logged_even_if_the_log_writer_cannot_start() {
    let output = service(&[NO_THREADS, ("LOG_LEVEL", "secret-level")])
        .output()
        .unwrap();

    assert_startup_failure(&output);
    let lines = log_lines(&output.stdout);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["message"], "invalid configuration");
    assert_eq!(lines[0]["variable"], "LOG_LEVEL");
}

/// Unlike a pipe, a file cannot stall, and is written without a time limit.
#[test]
fn a_log_writer_that_cannot_start_is_logged_to_a_file() {
    let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join("no-log-writer.log");

    let status = service(&[NO_THREADS])
        .stdout(File::create(&path).unwrap())
        .status()
        .unwrap();

    assert_eq!(status.code(), Some(1), "{status}");
    let lines = log_lines(&fs::read(&path).unwrap());
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert_eq!(lines[0]["message"], "cannot start log writer");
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

/// Waits for the process to exit by itself. Returns `None` if it has not within `limit`.
fn exit_status(child: &mut Child, limit: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(5));
    }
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

    /// Waits for the next line and returns it.
    fn next_line(&mut self) -> Value {
        let line = self.stdout.recv_timeout(EXIT_TIMEOUT).unwrap();
        let value = serde_json::from_str(&line).unwrap();
        self.read.push(line);
        value
    }

    /// Waits for the line, which must be the next one, and returns it.
    fn wait_for_line(&mut self, message: &str) -> Value {
        let line = self.next_line();
        assert_eq!(line["message"], message, "{line}");
        line
    }

    /// Waits until the service exits by itself. Returns its exit code, which is `None` if a
    /// signal ended it, and its log lines.
    fn wait_for_exit(mut self) -> (Option<i32>, Vec<Value>) {
        let status = exit_status(&mut self.child, EXIT_TIMEOUT)
            .unwrap_or_else(|| panic!("still running: {:?}", self.read));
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
            running.wait_until_listening().then(|| {
                let response = send(address, request).unwrap();
                // Written from a thread of its own, so it can follow the response.
                while running.next_line()["message"] != "http request" {}
                response
            })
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
    assert_greeting(&response);
    (address, lines)
}

fn assert_listening_and_request_lines(address: SocketAddr, lines: &[Value]) {
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0]["level"], "INFO");
    assert_eq!(lines[0]["message"], "listening");
    assert_eq!(lines[0]["address"], address.to_string());
    assert_eq!(lines[1]["level"], "INFO");
    assert_eq!(lines[1]["message"], "http request");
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
/// `src/main.rs` cover lines of libraries, and a 500, which no route of the program returns.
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
            lines.iter().any(|line| line["message"] == "http request"
                && line["http_response_status_code"] == status),
            "{lines:?}"
        );
        for line in lines {
            assert!(!line.to_string().contains("marker"), "{line}");
        }
    }
}

/// The tests in `src/main.rs` cover a route with a parameter, and calls to upstreams, which the
/// program has neither of.
#[test]
fn a_clients_path_and_method_reach_no_log_line_and_no_span() {
    let collector = Collector::start();
    let variables = [(ENDPOINT, &*collector.endpoint()), ("LOG_LEVEL", "trace")];
    let requests = [("GET", "/path-marker"), ("method-marker", "/")].map(|(method, path)| {
        format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
    });

    let (_, lines) = serve_and_stop(&variables, &requests.each_ref().map(String::as_str));

    let request_lines: Vec<_> = lines
        .iter()
        .filter(|line| line["message"] == "http request")
        .collect();
    assert_eq!(request_lines.len(), 2, "{lines:?}");
    for line in &lines {
        assert!(!line.to_string().contains("marker"), "{line}");
    }
    assert_eq!(collector.spans().len(), 2);
    for export in collector.exports() {
        let text = String::from_utf8_lossy(&export.body);
        assert!(!text.contains("marker"), "{text}");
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
            "http request",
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
        running.wait_for_line("http request");

        running.signal("TERM");
        running.wait_for_line("shutting down");
        running.signal(name);

        let (code, lines) = running.wait_for_exit();
        assert_eq!(code, Some(1), "{lines:?}");
        assert_eq!(
            messages(&lines),
            [
                "listening",
                "http request",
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
            "http request",
            "http request",
            "stopped"
        ]
    );
    assert_eq!(lines[3]["http_response_status_code"], 503);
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

/// Enough requests that their lines, of over 400 bytes, are several times what the pipe and the
/// queue of log lines can hold.
const FLOOD: usize = 30_000;

/// Sends `count` requests over one connection and waits until every one is answered. The
/// correlation ID of each is its number, from 0, padded to the longest that is kept.
fn flood(address: SocketAddr, count: usize) {
    let mut connection = TcpStream::connect(address).unwrap();
    connection
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut sending = connection.try_clone().unwrap();
    // On a thread of its own, because the service stops reading if the answers are not read.
    let sender = thread::spawn(move || {
        for number in 0..count {
            let close = if number + 1 == count {
                "Connection: close\r\n"
            } else {
                ""
            };
            let request = format!(
                "GET / HTTP/1.1\r\nHost: localhost\r\nX-Correlation-ID: {number:0>128}\r\n\
                 {close}\r\n"
            );
            sending.write_all(request.as_bytes())?;
        }
        std::io::Result::Ok(())
    });
    let mut answers = String::new();
    connection
        .read_to_string(&mut answers)
        .unwrap_or_else(|error| {
            let answered = answers.matches("HTTP/1.1 200 OK").count();
            panic!("answered {answered} of {count} requests: {error}")
        });
    sender.join().unwrap().unwrap();
    assert_eq!(answers.matches("HTTP/1.1 200 OK").count(), count);
}

/// The number of a request of [`flood`], from its line.
fn flood_number(line: &Value) -> usize {
    assert_eq!(line["message"], "http request", "{line}");
    line["correlation_id"].as_str().unwrap().parse().unwrap()
}

#[test]
fn a_stalled_stdout_stops_neither_requests_nor_health_checks() {
    let (address, mut running) = start(&[]);
    let reading = Arc::clone(&running.reading);
    let stalled = reading.lock().unwrap();

    flood(address, FLOOD);
    for path in ["/livez", "/readyz"] {
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        let response = send(address, &request).unwrap();
        assert!(response.starts_with("HTTP/1.1 200 "), "{path}: {response}");
    }
    drop(stalled);

    // The lines from the start of the stall, in order, and then how many are missing.
    let mut kept = 0;
    let report = loop {
        let line = running.next_line();
        if line["message"] == "log lines dropped" {
            break line;
        }
        assert_eq!(flood_number(&line), kept);
        kept += 1;
    };
    assert_eq!(report["level"], "WARN");
    assert_eq!(report["count"], FLOOD - kept, "{report}");

    // Lines are logged again, and nothing more is said about the dropped ones.
    assert_greeting(&send(address, GET_ROOT).unwrap());
    running.wait_for_line("http request");
}

#[test]
fn no_line_is_dropped_while_stdout_is_read() {
    let (address, mut running) = start(&[]);

    // More bytes of lines than the queue can hold.
    flood(address, FLOOD);

    for number in 0..FLOOD {
        assert_eq!(flood_number(&running.next_line()), number);
    }
}

#[test]
fn a_stalled_stdout_does_not_delay_the_exit() {
    // With every request finished, the service waits for its last lines until the shutdown
    // timeout or a second signal.
    for (timeout, unfinished_request, second_signal, expected) in [
        ("300", false, false, 0),
        ("300", true, false, 1),
        ("60000", false, true, 1),
    ] {
        let (address, mut running) = start(&[("HTTP_SHUTDOWN_TIMEOUT_MS", timeout)]);
        let reading = Arc::clone(&running.reading);
        let stalled = reading.lock().unwrap();
        // Far more than the pipe holds, so the service cannot write its last lines.
        flood(address, 1000);
        let _unfinished = unfinished_request.then(|| send_unfinished_request(address));

        let started = Instant::now();
        running.signal("TERM");
        thread::sleep(Duration::from_millis(100));
        assert!(TcpStream::connect(address).is_err());
        if second_signal {
            assert!(running.child.try_wait().unwrap().is_none());
            running.signal("INT");
        }

        let status =
            exit_status(&mut running.child, Duration::from_secs(2)).expect("still running");
        assert_eq!(status.code(), Some(expected), "{timeout} {second_signal}");
        if !second_signal {
            assert!(started.elapsed() >= Duration::from_millis(300));
        }
        drop(stalled);
    }
}

/// A pipe that nothing reads, already full, so that whoever writes to it waits. Returns its two
/// ends. Keep the first one until the writing is over.
fn full_pipe() -> (PipeReader, PipeWriter) {
    let (reader, writer) = std::io::pipe().unwrap();
    let mut filling = writer.try_clone().unwrap();
    let filled = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&filled);
    // Waits for good once the pipe is full, and ends with an error when the reader is dropped.
    thread::spawn(move || {
        while filling.write_all(&[b'\n'; 4096]).is_ok() {
            count.fetch_add(1, Ordering::Relaxed);
        }
    });
    // The pipe is full once the writing has started and then stopped.
    let mut before = 0;
    loop {
        thread::sleep(Duration::from_millis(50));
        let now = filled.load(Ordering::Relaxed);
        if now > 0 && now == before {
            return (reader, writer);
        }
        before = now;
    }
}

/// Waits for a start that fails to exit with code 1, and kills it if it does not.
fn assert_start_fails(mut command: Command) {
    let mut child = command.spawn().unwrap();
    // The writer that `command` holds would otherwise keep the other end open.
    drop(command);
    let Some(status) = exit_status(&mut child, EXIT_TIMEOUT) else {
        let _ = child.kill();
        panic!("still running");
    };
    assert_eq!(status.code(), Some(1), "{status}");
}

/// The service that cannot start its log writer, with at most `descriptors` open files, so that
/// it may not be able to set up what it needs to write without the writer.
fn service_without_threads_or_descriptors(descriptors: u32) -> Command {
    let mut command = Command::new("sh");
    command
        .args(["-c", &format!(r#"ulimit -n {descriptors} && exec "$0""#)])
        .arg(SERVICE)
        .env_clear()
        .envs([NO_THREADS]);
    command
}

#[test]
fn a_stalled_stdout_does_not_keep_a_start_short_of_descriptors_from_exiting() {
    // Too few to set up anything, and enough for part of it.
    for descriptors in [6, 9] {
        let (_reader, writer) = full_pipe();
        let mut command = service_without_threads_or_descriptors(descriptors);
        command.stdout(writer);

        assert_start_fails(command);
    }
}

/// Such as the socket to a system's log collector. A socket cannot be written without waiting and
/// without changing it for others, so the line is lost.
#[test]
fn a_log_writer_that_cannot_start_writes_nothing_to_a_socket() {
    let (stdout, mut reader) = UnixStream::pair().unwrap();
    let mut command = service(&[NO_THREADS]);
    command.stdout(OwnedFd::from(stdout));

    assert_start_fails(command);

    let mut written = Vec::new();
    reader.read_to_end(&mut written).unwrap();
    assert!(written.is_empty(), "{written:?}");
}

#[test]
fn a_stalled_socket_does_not_keep_a_failed_start_from_exiting() {
    let (mut stdout, _reader) = UnixStream::pair().unwrap();
    stdout.set_nonblocking(true).unwrap();
    while stdout.write(&[b'\n'; 4096]).is_ok() {}
    stdout.set_nonblocking(false).unwrap();
    let mut command = service(&[NO_THREADS]);
    command.stdout(OwnedFd::from(stdout));

    assert_start_fails(command);
}

#[test]
fn another_writer_on_the_pipe_does_not_keep_a_failed_start_from_exiting() {
    let (mut reader, writer) = full_pipe();
    let mut command = service(&[NO_THREADS]);
    command.stdout(writer);
    let mut child = command.spawn().unwrap();
    drop(command);
    // Long enough for the service to be waiting for room.
    thread::sleep(Duration::from_millis(200));

    // The writer of `full_pipe`, which already waits, takes the room before the service can.
    reader.read_exact(&mut [0; 4096]).unwrap();

    let Some(status) = exit_status(&mut child, EXIT_TIMEOUT) else {
        let _ = child.kill();
        panic!("still running");
    };
    assert_eq!(status.code(), Some(1), "{status}");
}

/// A pipe on Linux has 16 pages, so this leaves one, which the first write takes. After that the
/// pipe does not say that it can be written to, although the page has room.
#[cfg(target_os = "linux")]
#[test]
fn an_almost_full_pipe_gets_only_whole_lines() {
    let (mut reader, mut writer) = std::io::pipe().unwrap();
    writer.write_all(&[b'\n'; 15 * 4096]).unwrap();
    let mut command = service(&[
        NO_THREADS,
        ("HTTP_HOST", "host"),
        ("HTTP_PORT", "port"),
        ("LOG_LEVEL", "level"),
    ]);
    command.stdout(writer);

    assert_start_fails(command);

    let mut written = Vec::new();
    reader.read_to_end(&mut written).unwrap();
    let lines = log_lines(&written[15 * 4096..]);
    assert_eq!(lines.len(), 3, "{lines:?}");
}

/// The mode is shared with every process that has the same pipe, such as the one that started
/// the service.
#[test]
fn a_log_writer_that_cannot_start_leaves_a_blocking_pipe_blocking() {
    let (reader, mut writer) = std::io::pipe().unwrap();
    let mut command = service(&[NO_THREADS]);
    command.stdout(writer.try_clone().unwrap());

    assert_start_fails(command);

    // Once the pipe is full, a write waits if it is blocking, and fails if it is not.
    let (sender, failed) = mpsc::channel();
    thread::spawn(move || {
        let error = loop {
            if let Err(error) = writer.write_all(&[b'\n'; 4096]) {
                break error;
            }
        };
        let _ = sender.send(error);
    });
    let error = failed.recv_timeout(Duration::from_millis(300));
    assert!(error.is_err(), "the write did not wait: {error:?}");
    drop(reader);
}

#[test]
fn a_stalled_stdout_does_not_keep_a_failed_start_from_exiting() {
    let taken = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port().to_string();
    for (variables, expected) in [
        (&[("LOG_LEVEL", "loud")][..], 1),
        (&[("HTTP_PORT", &*port)], 1),
        // A panic while the async runtime is built.
        (&[("TOKIO_WORKER_THREADS", "0")], 101),
        (&[NO_THREADS], 1),
    ] {
        let (_reader, writer) = full_pipe();
        let mut child = service(variables).stdout(writer).spawn().unwrap();

        let Some(status) = exit_status(&mut child, EXIT_TIMEOUT) else {
            let _ = child.kill();
            panic!("still running with {variables:?}");
        };
        assert_eq!(status.code(), Some(expected), "{variables:?}");
    }
}

const ENDPOINT: &str = "OTEL_EXPORTER_OTLP_ENDPOINT";

/// Starts the service, sends it the requests and stops it with a signal, which must succeed.
/// Returns the responses and the log lines.
fn serve_and_stop(variables: &[(&str, &str)], requests: &[&str]) -> (Vec<String>, Vec<Value>) {
    let (address, running) = start(variables);
    let responses = requests
        .iter()
        .map(|request| send(address, request).unwrap())
        .collect();
    running.signal("TERM");
    let (code, lines) = running.wait_for_exit();
    assert_eq!(code, Some(0), "{lines:?}");
    (responses, lines)
}

#[test]
fn a_request_arrives_at_the_collector_as_a_span_of_this_service() {
    let collector = Collector::start();
    let mut instances = Vec::new();

    for _ in 0..2 {
        let (responses, lines) = serve_and_stop(&[(ENDPOINT, &collector.endpoint())], &[GET_ROOT]);

        assert_greeting(&responses[0]);
        assert_eq!(
            messages(&lines),
            ["listening", "http request", "shutting down", "stopped"]
        );
        let exports = collector.resource_spans();
        assert_eq!(exports.len(), instances.len() + 1);
        let service = &exports
            .last()
            .unwrap()
            .resource
            .as_ref()
            .unwrap()
            .attributes;
        assert_eq!(
            attribute(service, "service.name").unwrap(),
            env!("CARGO_PKG_NAME")
        );
        assert_eq!(
            attribute(service, "service.version").unwrap(),
            env!("CARGO_PKG_VERSION")
        );
        let instance = attribute(service, "service.instance.id").unwrap();
        assert_eq!(Uuid::parse_str(&instance).unwrap().get_version_num(), 4);
        assert!(!instances.contains(&instance), "{instance} was used twice");
        instances.push(instance);
    }

    let spans = collector.spans();
    assert_eq!(spans.len(), 2);
    for span in spans {
        assert_eq!(span.name, "GET /");
        assert_eq!(span.kind(), SpanKind::Server);
    }
}

#[test]
fn a_request_arrives_at_the_collector_in_the_duration_histogram() {
    let collector = Collector::start();

    serve_and_stop(&[(ENDPOINT, &collector.endpoint())], &[GET_ROOT]);

    let identity = |attributes: &[_]| {
        ["service.name", "service.version", "service.instance.id"]
            .map(|key| attribute(attributes, key).unwrap())
    };
    let metric_sender = collector.resource_metrics().remove(0).resource.unwrap();
    let span_sender = collector.resource_spans().remove(0).resource.unwrap();
    assert_eq!(
        identity(&metric_sender.attributes),
        identity(&span_sender.attributes)
    );

    let metrics = collector.metrics();
    assert_eq!(metrics.len(), 1, "{metrics:?}");
    assert_eq!(metrics[0].name, "http.server.request.duration");
    assert_eq!(metrics[0].unit, "s");
    let Some(metric::Data::Histogram(histogram)) = &metrics[0].data else {
        panic!("{metrics:?}");
    };
    assert_eq!(
        histogram.aggregation_temporality(),
        AggregationTemporality::Cumulative
    );
    let [point] = &histogram.data_points[..] else {
        panic!("{histogram:?}");
    };
    assert_eq!(point.count, 1);
    // In seconds, so a request that takes milliseconds is far below one.
    assert!(point.sum.unwrap() < 1.0, "{point:?}");
    assert_eq!(
        point.explicit_bounds,
        [
            0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0
        ]
    );
    let mut labels: Vec<_> = point
        .attributes
        .iter()
        .map(|label| {
            (
                &*label.key,
                attribute(&point.attributes, &label.key).unwrap(),
            )
        })
        .collect();
    labels.sort_unstable();
    assert_eq!(
        labels,
        [
            ("http.request.method", "GET".to_owned()),
            ("http.response.status_code", "200".to_owned()),
            ("http.route", "/".to_owned()),
            ("url.scheme", "http".to_owned()),
        ]
    );
}

#[test]
fn without_an_endpoint_nothing_is_exported() {
    let collector = Collector::start();
    // Neither may turn telemetry on.
    let variables = [
        ("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", &*collector.endpoint()),
        ("OTEL_TRACES_EXPORTER", "otlp"),
    ];

    let (_, lines) = serve_and_stop(&variables, &[GET_ROOT]);

    assert_eq!(
        messages(&lines),
        ["listening", "http request", "shutting down", "stopped"]
    );
    assert!(collector.exports().is_empty());
}

#[test]
fn an_invalid_endpoint_is_logged_without_its_value() {
    // Valid by itself, but too long for a URL once the path for traces is added.
    let too_long = format!("{:a<65530}", "http://collector/secret/");
    for value in [
        "",
        "https://secret-host",
        "http://user:secret@collector",
        &too_long,
    ] {
        let output = service(&[(ENDPOINT, value)]).output().unwrap();

        assert_startup_failure(&output);
        assert!(!String::from_utf8_lossy(&output.stdout).contains("secret"));
        let lines = log_lines(&output.stdout);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["level"], "ERROR");
        assert_eq!(lines[0]["message"], "invalid configuration");
        assert_eq!(lines[0]["variable"], ENDPOINT);
    }
}

#[test]
fn exports_go_below_the_path_of_the_endpoint() {
    for (path, prefix) in [
        ("/", ""),
        ("/some/path", "/some/path"),
        ("/some/path/", "/some/path"),
    ] {
        let collector = Collector::start();
        let endpoint = collector.endpoint() + path;

        serve_and_stop(&[(ENDPOINT, &endpoint)], &[GET_ROOT]);

        let mut paths: Vec<_> = collector.exports().into_iter().map(|e| e.path).collect();
        paths.sort_unstable();
        assert_eq!(
            paths,
            [
                format!("{prefix}/v1/metrics"),
                format!("{prefix}/v1/traces")
            ]
        );
    }
}

#[test]
fn other_telemetry_and_proxy_variables_have_no_effect() {
    let collector = Collector::start();
    // Nothing listens there.
    let nowhere = "http://127.0.0.1:1";

    serve_and_stop(
        &[
            (ENDPOINT, &collector.endpoint()),
            ("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT", nowhere),
            ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/json"),
            ("OTEL_EXPORTER_OTLP_COMPRESSION", "gzip"),
            ("OTEL_EXPORTER_OTLP_TIMEOUT", "0"),
            (
                "OTEL_EXPORTER_OTLP_HEADERS",
                "x-other=header-marker,content-type=header-marker",
            ),
            ("OTEL_SDK_DISABLED", "true"),
            ("OTEL_TRACES_SAMPLER", "always_off"),
            ("OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT", "0"),
            ("OTEL_BSP_MAX_QUEUE_SIZE", "0"),
            ("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", nowhere),
            ("OTEL_EXPORTER_OTLP_METRICS_PROTOCOL", "http/json"),
            ("OTEL_EXPORTER_OTLP_METRICS_TEMPORALITY_PREFERENCE", "delta"),
            ("OTEL_METRIC_EXPORT_INTERVAL", "1"),
            ("OTEL_SERVICE_NAME", "other"),
            (
                "OTEL_RESOURCE_ATTRIBUTES",
                "service.version=other,team=other",
            ),
            ("HTTP_PROXY", nowhere),
            ("http_proxy", nowhere),
            ("ALL_PROXY", nowhere),
            ("all_proxy", nowhere),
        ],
        &[GET_ROOT],
    );

    let spans = collector.spans();
    assert_eq!(spans.len(), 1);
    assert_eq!(attribute(&spans[0].attributes, "http.route").unwrap(), "/");
    let resource = collector.resource_spans().remove(0).resource.unwrap();
    assert!(!format!("{resource:?}").contains("other"), "{resource:?}");
    let resource = collector.resource_metrics().remove(0).resource.unwrap();
    assert!(!format!("{resource:?}").contains("other"), "{resource:?}");
    let Some(metric::Data::Histogram(histogram)) = collector.metrics().remove(0).data else {
        panic!("the duration should be a histogram");
    };
    assert_eq!(
        histogram.aggregation_temporality(),
        AggregationTemporality::Cumulative
    );
    let exports = collector.exports();
    // One for each signal, although the variables ask for metrics every millisecond.
    assert_eq!(exports.len(), 2);
    for export in exports {
        let head = export.head.to_lowercase();
        assert!(!head.contains("marker"), "{head}");
        assert!(
            head.contains("content-type: application/x-protobuf\r\n"),
            "{head}"
        );
    }
}

/// The tests in `src/main.rs` cover a handler that fails or logs, which no route of the program
/// does.
#[test]
fn query_headers_body_and_client_do_not_reach_the_collector() {
    let collector = Collector::start();
    let body = "body-marker";
    let request = format!(
        "POST /unknown?token=query-marker HTTP/1.1\r\nHost: host-marker\r\n\
         Connection: close\r\nAuthorization: header-marker\r\nUser-Agent: agent-marker\r\n\
         X-Forwarded-For: client-marker\r\nX-Request-ID: id-marker\r\n\
         X-Correlation-ID: checkout-42\r\nBaggage: key=baggage-marker\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );

    serve_and_stop(
        &[(ENDPOINT, &collector.endpoint()), ("LOG_LEVEL", "trace")],
        &[&request],
    );

    let spans = collector.spans();
    assert_eq!(spans.len(), 1);
    let mut names: Vec<_> = spans[0].attributes.iter().map(|a| &*a.key).collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "correlation_id",
            "http.request.method",
            "http.response.status_code",
            "network.protocol.version",
            "request_id",
            "url.scheme",
        ]
    );
    for export in collector.exports() {
        for part in [export.head.as_bytes(), &export.body] {
            let text = String::from_utf8_lossy(part);
            assert!(!text.contains("marker"), "{text}");
        }
        // Only the span has the IDs: they would give every request its own time series.
        let has_id = String::from_utf8_lossy(&export.body).contains("checkout-42");
        assert_eq!(has_id, export.path == "/v1/traces", "{}", export.path);
    }
}

#[test]
fn the_log_level_does_not_change_traces_and_exports_are_not_logged() {
    for (level, expected) in [
        ("error", &[][..]),
        (
            "trace",
            &["listening", "http request", "shutting down", "stopped"],
        ),
    ] {
        let collector = Collector::start();
        // A name, so that resolving it could be logged too.
        let endpoint = collector.endpoint().replace("127.0.0.1", "localhost");
        let address = free_address();
        let mut running = Running::start(
            &[(ENDPOINT, &endpoint), ("LOG_LEVEL", level)],
            address.port(),
        );
        first_response(&mut running, address, GET_ROOT).expect("the service should start");

        running.signal("TERM");

        let (code, lines) = running.wait_for_exit();
        assert_eq!(code, Some(0), "{lines:?}");
        assert_eq!(messages(&lines), expected);
        assert_eq!(collector.spans().len(), 1, "{level}");
    }
}

#[test]
fn spans_are_exported_while_the_service_runs() {
    let collector = Collector::start();
    let (address, _running) = start(&[(ENDPOINT, &collector.endpoint())]);
    // Twice, because the collector may have closed the first connection.
    for sent in 1..=2 {
        send(address, GET_ROOT).unwrap();

        let deadline = Instant::now() + EXIT_TIMEOUT;
        while collector.spans().len() < sent {
            assert!(Instant::now() < deadline, "export {sent} is missing");
            thread::sleep(Duration::from_millis(20));
        }
    }
}

/// An address that accepts connections but never answers.
fn stalled_collector() -> (TcpListener, String) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    (listener, endpoint)
}

#[test]
fn a_stalled_collector_delays_the_exit_by_five_seconds_or_the_shutdown_timeout() {
    for (timeout, limit) in [("60000", 5000), ("300", 300)] {
        let (_listener, endpoint) = stalled_collector();
        let variables = [
            (ENDPOINT, &*endpoint),
            ("HTTP_SHUTDOWN_TIMEOUT_MS", timeout),
        ];
        let (address, running) = start(&variables);
        send(address, GET_ROOT).unwrap();

        let started = Instant::now();
        running.signal("TERM");

        let (code, lines) = running.wait_for_exit();
        let elapsed = started.elapsed();
        assert_eq!(code, Some(0), "{lines:?}");
        assert_flush_failed(&lines, "ran out of time");
        let limit = Duration::from_millis(limit);
        assert!(elapsed >= limit, "{elapsed:?} for {limit:?}");
        assert!(
            elapsed < limit + Duration::from_secs(1),
            "{elapsed:?} for {limit:?}"
        );
    }
}

/// The only line about telemetry is the one about the flush, before `stopped`.
fn assert_flush_failed(lines: &[Value], error: &str) {
    assert_eq!(
        messages(lines),
        [
            "listening",
            "http request",
            "shutting down",
            "telemetry flush failed",
            "stopped"
        ]
    );
    assert_eq!(lines[3]["level"], "WARN");
    let logged = lines[3]["error"].as_str().unwrap();
    assert!(logged.contains(error), "{logged}");
}

#[test]
fn a_flush_to_a_collector_that_is_down_is_logged() {
    // Nothing listens there.
    let variables = [(ENDPOINT, "http://127.0.0.1:1")];

    let (_, lines) = serve_and_stop(&variables, &[GET_ROOT]);

    assert_flush_failed(&lines, "refused");
}

#[test]
fn a_second_signal_stops_the_service_while_the_collector_stalls() {
    let (_listener, endpoint) = stalled_collector();
    let (address, mut running) = start(&[(ENDPOINT, &endpoint)]);
    send(address, GET_ROOT).unwrap();
    running.wait_for_line("http request");
    running.signal("TERM");
    running.wait_for_line("shutting down");
    // The flush has started, because nothing else is left to wait for.
    thread::sleep(Duration::from_millis(100));

    let interrupted = Instant::now();
    running.signal("INT");

    let (code, lines) = running.wait_for_exit();
    assert!(interrupted.elapsed() < Duration::from_secs(1));
    assert_eq!(code, Some(1), "{lines:?}");
    assert_eq!(
        messages(&lines),
        [
            "listening",
            "http request",
            "shutting down",
            "shutdown interrupted"
        ]
    );
}

/// Without a flush, nothing may wait for the collector.
#[test]
fn a_stalled_collector_does_not_delay_the_exit_after_the_shutdown_timeout() {
    let (_listener, endpoint) = stalled_collector();
    let variables = [(ENDPOINT, &*endpoint), ("HTTP_SHUTDOWN_TIMEOUT_MS", "300")];
    let (address, running) = start(&variables);
    // Something to send.
    send(address, GET_ROOT).unwrap();
    let _unfinished = send_unfinished_request(address);

    let started = Instant::now();
    running.signal("TERM");

    let (code, lines) = running.wait_for_exit();
    assert_eq!(code, Some(1), "{lines:?}");
    let elapsed = started.elapsed();
    assert!(elapsed < Duration::from_millis(1300), "{elapsed:?}");
}

#[test]
fn a_request_with_a_traceparent_continues_the_callers_trace() {
    let collector = Collector::start();
    let request = "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
                   traceparent: 00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01\r\n\
                   tracestate: vendor=state-marker\r\n\r\n";

    let (_, lines) = serve_and_stop(
        &[(ENDPOINT, &collector.endpoint()), ("LOG_LEVEL", "trace")],
        &[request],
    );

    let spans = collector.spans();
    assert_eq!(spans.len(), 1);
    assert_eq!(hex(&spans[0].trace_id), "4bf92f3577b34da6a3ce929d0e0e4736");
    assert_eq!(hex(&spans[0].parent_span_id), "00f067aa0ba902b7");
    assert_eq!(spans[0].trace_state, "vendor=state-marker");
    let line = lines.iter().find(|line| line["message"] == "http request");
    let line = line.unwrap();
    assert_eq!(line["trace_id"], "4bf92f3577b34da6a3ce929d0e0e4736");
    assert_eq!(line["span_id"], hex(&spans[0].span_id));
    assert!(!format!("{lines:?}").contains("state-marker"), "{lines:?}");
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Takes about 15 seconds, because spans are sent every 5.
#[test]
fn an_outage_is_logged_once_when_it_starts_and_once_when_it_ends() {
    let address = free_address();
    let endpoint = format!("http://{address}");
    let (service, mut running) = start(&[(ENDPOINT, &endpoint), ("LOG_LEVEL", "trace")]);
    let ready = "GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n";

    assert_greeting(&send(service, GET_ROOT).unwrap());
    let response = send(service, ready).unwrap();
    assert!(response.starts_with("HTTP/1.1 200 "), "{response}");
    running.wait_for_line("http request");
    running.wait_for_line("http request");
    let failure = running.wait_for_line("telemetry export failed");
    // A second export fails too, without a line.
    assert_greeting(&send(service, GET_ROOT).unwrap());
    running.wait_for_line("http request");
    thread::sleep(Duration::from_secs(6));

    let collector = Collector::serve_on(TcpListener::bind(address).unwrap());
    assert_greeting(&send(service, GET_ROOT).unwrap());
    running.wait_for_line("http request");
    let recovery = running.wait_for_line("telemetry export recovered");
    running.signal("TERM");

    let (code, lines) = running.wait_for_exit();
    assert_eq!(code, Some(0), "{lines:?}");
    assert_eq!(
        messages(&lines)[lines.len() - 2..],
        ["shutting down", "stopped"]
    );
    assert!(!collector.spans().is_empty());
    assert_eq!(failure["level"], "WARN");
    let error = failure["error"].as_str().unwrap();
    assert!(error.contains("refused"), "{error}");
    assert_eq!(recovery["level"], "INFO");
}

#[test]
fn spans_that_do_not_fit_in_the_queue_are_dropped_without_delaying_requests() {
    let collector = Collector::start();
    let stalled = collector.stall();
    let (address, running) = start(&[(ENDPOINT, &collector.endpoint())]);
    // More than one export of 512 and a queue of 2048 can hold.
    let requests = 3000;

    let started = Instant::now();
    for _ in 0..requests {
        assert_greeting(&send(address, GET_ROOT).unwrap());
    }
    // Shorter than the time that one export can take.
    assert!(started.elapsed() < Duration::from_secs(8));
    drop(stalled);
    running.signal("TERM");

    let (code, lines) = running.wait_for_exit();
    assert_eq!(code, Some(0), "{:?}", lines.last());
    let spans = collector.spans().len();
    assert!((2048..=2048 + 512).contains(&spans), "{spans}");
}

#[test]
fn a_flush_that_the_collector_rejects_is_logged() {
    let collector = Collector::start();
    // A collector can quote what it rejects, such as a span's `tracestate`.
    collector.answer_partial_success(1, "invalid state vendor=state-marker");

    let (_, lines) = serve_and_stop(&[(ENDPOINT, &collector.endpoint())], &[GET_ROOT]);

    assert_flush_failed(&lines, "the collector rejected 1 ");
    assert!(!format!("{lines:?}").contains("state-marker"), "{lines:?}");
    // Once for each signal: a partial success is not retried.
    assert_eq!(collector.exports().len(), 2);
}

/// Such as a page from a proxy that sends exports to a user interface.
#[test]
fn a_response_that_cannot_be_read_is_a_failed_export() {
    let collector = Collector::start();
    collector.answer_with("<html>wrong endpoint</html>");

    let (_, lines) = serve_and_stop(&[(ENDPOINT, &collector.endpoint())], &[GET_ROOT]);

    assert_flush_failed(&lines, "could not be read");
}

/// Takes about 15 seconds, because spans are sent every 5.
#[test]
fn an_outage_lasts_while_the_collector_rejects_spans() {
    let collector = Collector::start();
    collector.answer_partial_success(1, "too old");
    let (address, mut running) = start(&[(ENDPOINT, &collector.endpoint())]);

    send(address, GET_ROOT).unwrap();
    running.wait_for_line("http request");
    let failure = running.wait_for_line("telemetry export failed");
    send(address, GET_ROOT).unwrap();
    running.wait_for_line("http request");
    thread::sleep(Duration::from_secs(6));
    // A warning, with nothing rejected, is a success.
    collector.answer_partial_success(0, "slow down");
    send(address, GET_ROOT).unwrap();
    // Had the second export counted as a success, the recovery would be logged before this.
    running.wait_for_line("http request");
    running.wait_for_line("telemetry export recovered");

    let error = failure["error"].as_str().unwrap();
    assert!(error.contains("rejected 1"), "{error}");
}
