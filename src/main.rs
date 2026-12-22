mod config;
mod logging;
mod request_log;

#[cfg(test)]
#[path = "../tests/common/log_lines.rs"]
mod log_lines;

use std::process::ExitCode;

use axum::{Router, middleware, routing::get};

use config::Config;

#[tokio::main]
async fn main() -> ExitCode {
    let config = match Config::load(|name| std::env::var_os(name)) {
        Ok(config) => config,
        Err(invalid) => {
            logging::init(Config::default().log_level);
            for setting in invalid {
                tracing::error!(
                    variable = setting.name,
                    expected = setting.expected,
                    "invalid configuration"
                );
            }
            return ExitCode::FAILURE;
        }
    };

    logging::init(config.log_level);

    let address = config.http_address;
    let listener = match tokio::net::TcpListener::bind(address).await {
        Ok(listener) => listener,
        Err(error) => {
            tracing::error!(%address, %error, "cannot open port");
            return ExitCode::FAILURE;
        }
    };

    tracing::info!(%address, "listening");

    axum::serve(listener, router())
        .await
        .expect("axum::serve should never return an error");
    ExitCode::SUCCESS
}

fn router() -> Router {
    with_middleware(routes())
}

fn routes() -> Router {
    Router::new().route("/", get(greet))
}

/// Adds what every route shares, including unknown paths and wrong methods.
fn with_middleware(routes: Router) -> Router {
    routes.layer(middleware::from_fn(request_log::log_request))
}

async fn greet() -> &'static str {
    "Hello, world!"
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashSet,
        io,
        sync::{Arc, Mutex},
        time::Duration,
    };

    use axum::{
        Router,
        body::{Body, to_bytes},
        extract::Path,
        http::{HeaderValue, Request, Response, StatusCode, header},
        routing::get,
    };
    use serde_json::Value;
    use tower::ServiceExt;
    use tracing::{Level, subscriber::DefaultGuard};
    use uuid::{Uuid, Variant, Version};

    use super::{log_lines::log_lines, logging, router, routes, with_middleware};

    /// Collects this thread's log lines. Each test runs on its own thread.
    ///
    /// Every test that sends a request needs one: `tracing` can disable a log call for the
    /// whole process if a thread that collects nothing reaches it first.
    struct Logs {
        buffer: Buffer,
        _guard: DefaultGuard,
    }

    #[derive(Clone, Default)]
    struct Buffer(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Logs {
        fn capture(level: Level) -> Self {
            let buffer = Buffer::default();
            let writer = buffer.clone();
            let subscriber = logging::subscriber(level, move || writer.clone());
            Self {
                buffer,
                _guard: tracing::subscriber::set_default(subscriber),
            }
        }

        /// Returns the lines written since the last call.
        fn take(&self) -> Vec<Value> {
            log_lines(&std::mem::take(&mut *self.buffer.0.lock().unwrap()))
        }

        fn take_one(&self) -> Value {
            let mut lines = self.take();
            assert_eq!(lines.len(), 1, "{lines:?}");
            lines.remove(0)
        }
    }

    /// The real routes, and others that the service does not ship, behind the real middleware.
    fn router_with_test_routes() -> Router {
        with_middleware(
            routes()
                .route(
                    "/status/{code}",
                    get(|Path(code): Path<u16>| async move { StatusCode::from_u16(code).unwrap() }),
                )
                .route(
                    "/slow",
                    get(|| async { std::thread::sleep(Duration::from_millis(20)) }),
                )
                .route(
                    "/log",
                    get(|| async {
                        let nested = tracing::error_span!("nested", request_id = "nested");
                        nested.in_scope(|| tracing::error!(name = "handler", "working"));
                    }),
                )
                .route(
                    "/own-ids",
                    get(|| async { [("x-request-id", "own"), ("x-correlation-id", "own")] }),
                )
                .route(
                    "/never",
                    get(|| async {
                        tracing::info!("waiting");
                        std::future::pending::<()>().await
                    }),
                ),
        )
    }

    async fn send(router: Router, request: Request<Body>) -> Response<Body> {
        router.oneshot(request).await.unwrap()
    }

    fn request(method: &str, uri: &str) -> Request<Body> {
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap()
    }

    fn header<'a>(response: &'a Response<Body>, name: &str) -> &'a str {
        let values: Vec<_> = response.headers().get_all(name).iter().collect();
        assert_eq!(values.len(), 1, "{name}: {values:?}");
        values[0].to_str().unwrap()
    }

    /// Checks for a full lower-case UUID v7.
    fn assert_generated(id: &str) {
        let uuid = Uuid::parse_str(id).unwrap_or_else(|error| panic!("{error}: {id}"));
        assert_eq!(uuid.get_version(), Some(Version::SortRand), "{id}");
        assert_eq!(uuid.get_variant(), Variant::RFC4122, "{id}");
        assert_eq!(uuid.hyphenated().to_string(), id);
    }

    #[tokio::test]
    async fn get_root_returns_plain_text_greeting() {
        let _logs = Logs::capture(Level::INFO);

        let response = send(router(), request("GET", "/")).await;

        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "text/plain; charset=utf-8"
        );
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(&body[..], b"Hello, world!");
    }

    #[tokio::test]
    async fn every_request_logs_one_line() {
        let logs = Logs::capture(Level::INFO);

        for (method, path, status, level) in [
            ("GET", "/", 200, "INFO"),
            ("GET", "/unknown", 404, "INFO"),
            ("POST", "/", 405, "INFO"),
            ("GET", "/status/302", 302, "INFO"),
            ("GET", "/status/499", 499, "INFO"),
            ("GET", "/status/500", 500, "ERROR"),
            ("GET", "/status/503", 503, "ERROR"),
            ("GET", "/status/599", 599, "ERROR"),
            ("GET", "/status/600", 600, "INFO"),
        ] {
            let response = send(router_with_test_routes(), request(method, path)).await;

            // The body has not been read, so the line does not wait for it to be sent.
            let line = logs.take_one();
            assert_eq!(response.status(), status);
            assert_eq!(line["level"], level, "{line}");
            assert_eq!(line["message"], "request");
            assert_eq!(line["method"], method);
            assert_eq!(line["path"], path);
            assert_eq!(line["status"], status);
            assert!(line["duration_ms"].is_u64(), "{line}");
        }
    }

    #[tokio::test]
    async fn duration_covers_the_handler() {
        let logs = Logs::capture(Level::INFO);

        send(router_with_test_routes(), request("GET", "/slow")).await;

        let line = logs.take_one();
        let duration = line["duration_ms"].as_u64().unwrap();
        assert!((20..10_000).contains(&duration), "{line}");
    }

    #[tokio::test]
    async fn query_headers_and_body_are_not_logged() {
        let logs = Logs::capture(Level::INFO);
        let request = Request::post("/?token=secret")
            .header(header::AUTHORIZATION, "secret")
            .body(Body::from("secret"))
            .unwrap();

        send(router(), request).await;

        let line = logs.take_one();
        assert_eq!(line["path"], "/");
        assert!(!line.to_string().contains("secret"), "{line}");
    }

    #[tokio::test]
    async fn a_client_that_disconnects_early_is_logged_without_a_status() {
        let logs = Logs::capture(Level::INFO);

        // The server drops a request whose client has gone.
        tokio::select! {
            biased;
            _ = send(router_with_test_routes(), request("GET", "/never")) => unreachable!(),
            () = std::future::ready(()) => {}
        }

        let lines = logs.take();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0]["message"], "waiting");
        let line = &lines[1];
        assert_eq!(line["level"], "WARN");
        assert_eq!(line["message"], "request");
        assert_eq!(line["method"], "GET");
        assert_eq!(line["path"], "/never");
        assert!(line["duration_ms"].is_u64(), "{line}");
        assert!(line.get("status").is_none(), "{line}");
        for line in &lines {
            assert_generated(line["request_id"].as_str().unwrap());
            assert_generated(line["correlation_id"].as_str().unwrap());
        }
    }

    #[tokio::test]
    async fn every_response_returns_the_generated_ids_in_its_log_line() {
        let logs = Logs::capture(Level::INFO);
        let mut seen = HashSet::new();

        for (method, path) in [
            ("GET", "/"),
            ("GET", "/"),
            ("GET", "/unknown"),
            ("POST", "/"),
            ("GET", "/status/500"),
            ("GET", "/own-ids"),
        ] {
            let response = send(router_with_test_routes(), request(method, path)).await;

            let line = logs.take_one();
            for (name, field) in [
                ("x-request-id", "request_id"),
                ("x-correlation-id", "correlation_id"),
            ] {
                let id = header(&response, name);
                assert_generated(id);
                assert_eq!(line[field], id, "{line}");
                assert!(seen.insert(id.to_owned()), "{id} was used twice");
            }
        }
    }

    #[tokio::test]
    async fn every_line_written_during_a_request_has_both_ids() {
        // The least verbose level must not lose the IDs.
        for level in [Level::ERROR, Level::TRACE] {
            let logs = Logs::capture(level);

            let response = send(router_with_test_routes(), request("GET", "/log")).await;

            let lines = logs.take();
            assert!(lines.iter().any(|line| line["message"] == "working"));
            for line in lines {
                assert_eq!(line["request_id"], header(&response, "x-request-id"));
                assert_eq!(
                    line["correlation_id"],
                    header(&response, "x-correlation-id")
                );
            }
        }
    }

    #[tokio::test]
    async fn an_incoming_request_id_is_ignored() {
        let logs = Logs::capture(Level::INFO);
        let sent = "01890a5d-ac96-774b-bcce-b302099a8057";
        let mut request = request("GET", "/");
        request
            .headers_mut()
            .insert("x-request-id", HeaderValue::from_static(sent));

        let response = send(router(), request).await;

        assert_generated(header(&response, "x-request-id"));
        assert_ne!(header(&response, "x-request-id"), sent);
        assert!(!logs.take_one().to_string().contains(sent));
    }

    #[tokio::test]
    async fn a_valid_correlation_id_is_kept() {
        let logs = Logs::capture(Level::INFO);

        for id in ["a", "AZaz09._-", &"x".repeat(128)] {
            let mut request = request("GET", "/");
            request
                .headers_mut()
                .insert("x-correlation-id", HeaderValue::from_str(id).unwrap());

            let response = send(router(), request).await;

            assert_eq!(header(&response, "x-correlation-id"), id);
            assert_eq!(logs.take_one()["correlation_id"], id);
        }
    }

    #[tokio::test]
    async fn an_invalid_or_repeated_correlation_id_is_replaced_and_not_logged() {
        let logs = Logs::capture(Level::TRACE);
        // Not hexadecimal, so a generated ID can never contain it.
        const MARKER: &str = "rejected_marker";
        let too_long = format!("{MARKER:x<129}");

        for values in [
            &[&b""[..]][..],
            &[b"rejected_marker value"],
            &[b"rejected_marker,value"],
            &[b"rejected_marker/value"],
            &[b"rejected_marker\"value"],
            &[b"rejected_marker\xc3\xa9"],
            &[b"rejected_marker\xff"],
            &[too_long.as_bytes()],
            &[b"rejected_marker-1", b"rejected_marker-2"],
            &[b"rejected_marker", b"rejected_marker"],
        ] {
            let mut request = request("GET", "/");
            for value in values {
                request
                    .headers_mut()
                    .append("x-correlation-id", HeaderValue::from_bytes(value).unwrap());
            }

            let response = send(router(), request).await;

            assert_eq!(response.status(), StatusCode::OK, "{values:?}");
            let id = header(&response, "x-correlation-id");
            assert_generated(id);
            let lines = logs.take();
            let requests = lines.iter().filter(|line| line["message"] == "request");
            assert_eq!(requests.count(), 1, "{lines:?}");
            for line in lines {
                assert_eq!(line["correlation_id"], id);
                assert!(!line.to_string().contains(MARKER), "{line}");
            }
        }
    }
}
