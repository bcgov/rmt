mod api_description;
mod body_limit;
mod config;
mod error;
mod headers;
mod health;
// The shipped service calls no upstream, so outside tests nothing uses the client. The test build
// has no exception, so Clippy still finds code that not even a test uses.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the shipped service calls no upstream")
)]
mod http_client;
mod logging;
mod request_log;
mod server;
mod shutdown;
mod telemetry;

#[cfg(test)]
#[path = "../tests/common/log_lines.rs"]
mod log_lines;

use std::{io, process::ExitCode, time::Duration};

use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, Version, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};

use tokio::{
    net::TcpListener,
    runtime::{Builder, Handle, Runtime},
};
use tracing::Level;
use utoipa_axum::router::OpenApiRouter;

use config::{Config, InvalidSetting};
use error::Error;
use logging::{BackgroundWriter, FlushOnPanic};
use server::Server;
use shutdown::{ShutdownTimes, Signals, Stopping};
use telemetry::{Metrics, Telemetry};

/// How long a client can take to send a request's headers. Also closes idle connections, so a
/// proxy's idle timeout should be shorter.
const HEADER_TIMEOUT: Duration = Duration::from_secs(30);

/// Not `#[tokio::main]`, which builds the runtime first: a panic there would not be logged.
fn main() -> ExitCode {
    let config = Config::load(|name| std::env::var_os(name));
    let log_level = config
        .as_ref()
        .map_or(Config::default().log_level, |config| config.log_level);
    // Every line goes through this, so that no thread waits for stdout.
    let logs = match BackgroundWriter::start(std::io::stdout(), log_level) {
        Ok(logs) => logs,
        Err(error) => return fail_without_log_writer(log_level, config.err(), &error),
    };
    let _flush = FlushOnPanic(logs.clone());

    let config = match config {
        Ok(config) => config,
        Err(invalid) => {
            logging::init(log_level, logs.clone(), None);
            log_invalid(invalid);
            logs.flush_before_exit();
            return ExitCode::FAILURE;
        }
    };

    // Before the final logging, which needs its tracer.
    let telemetry = logging::while_starting(log_level, logs.clone(), || {
        config.otlp_endpoint.as_deref().map(Telemetry::start)
    });
    logging::init(
        log_level,
        logs.clone(),
        telemetry.as_ref().map(Telemetry::tracer),
    );

    // Handlers run on `workers`. Signals and the shutdown have a runtime of their own, on
    // this thread, because handlers that run blocking code can stop every worker.
    let workers = runtime(&mut Builder::new_multi_thread());
    let supervisor = runtime(&mut Builder::new_current_thread());

    let code = serve(config, telemetry, logs, workers.handle(), &supervisor);
    // Dropping it instead would wait for blocking code.
    workers.shutdown_background();
    code
}

fn log_invalid(settings: Vec<InvalidSetting>) {
    for setting in settings {
        tracing::error!(
            variable = setting.name,
            expected = setting.expected,
            "invalid configuration"
        );
    }
}

/// Ends a start on which the thread that writes the log cannot be started. An invalid
/// configuration is reported as on any other start.
fn fail_without_log_writer(
    log_level: Level,
    invalid: Option<Vec<InvalidSetting>>,
    error: &io::Error,
) -> ExitCode {
    let logs = BackgroundWriter::unwritten();
    logging::init(log_level, logs.clone(), None);
    match invalid {
        Some(invalid) => log_invalid(invalid),
        None => tracing::error!(%error, "cannot start log writer"),
    }
    logs.write_without_thread();
    ExitCode::FAILURE
}

fn runtime(builder: &mut Builder) -> Runtime {
    builder
        .enable_all()
        .build()
        .expect("the async runtime should start")
}

fn serve(
    config: Config,
    telemetry: Option<Telemetry>,
    logs: BackgroundWriter,
    workers: &Handle,
    supervisor: &Runtime,
) -> ExitCode {
    // Before the port opens, so that no signal is missed once `listening` is logged.
    let mut signals = supervisor
        .block_on(async { Signals::listen() })
        .expect("the signal handlers should be installed");

    let address = config.http_address;
    // This thread accepts connections, so that it can close the port even if no worker is free.
    let listener = match supervisor.block_on(TcpListener::bind(address)) {
        Ok(listener) => listener,
        Err(error) => {
            tracing::error!(%address, %error, "cannot open port");
            logs.flush_before_exit();
            return ExitCode::FAILURE;
        }
    };

    tracing::info!(%address, "listening");

    let stopping = Stopping::default();
    let server = Server::new(
        workers.clone(),
        router(
            config.request_timeout,
            config.request_body_limit,
            stopping.clone(),
            telemetry.as_ref().map(Telemetry::metrics),
        ),
        HEADER_TIMEOUT,
    );
    supervisor.block_on(shutdown::serve_until_stopped(
        server,
        listener,
        stopping,
        ShutdownTimes {
            delay: config.shutdown_delay,
            timeout: config.shutdown_timeout,
        },
        logs,
        async |remaining| {
            if let Some(telemetry) = telemetry {
                telemetry.flush(remaining.min(telemetry::FLUSH_LIMIT)).await;
            }
        },
        async || signals.next().await,
    ))
}

fn router(
    request_timeout: Duration,
    request_body_limit: usize,
    stopping: Stopping,
    metrics: Option<Metrics>,
) -> Router {
    let routes = routes(stopping.clone());
    with_middleware(
        request_timeout,
        request_body_limit,
        stopping,
        metrics,
        routes,
    )
}

fn routes(stopping: Stopping) -> Router {
    api_description::into_router(endpoints()).with_state(stopping)
}

/// The service's own endpoints. Register each one here, so that the API description has it.
fn endpoints() -> OpenApiRouter<Stopping> {
    api_description::router()
        .routes(utoipa_axum::routes!(greet))
        .routes(utoipa_axum::routes!(health::livez))
        .routes(utoipa_axum::routes!(health::readyz))
}

/// Adds what every route shares, including unknown paths and wrong methods.
fn with_middleware(
    request_timeout: Duration,
    request_body_limit: usize,
    stopping: Stopping,
    metrics: Option<Metrics>,
    routes: Router,
) -> Router {
    routes
        .fallback(|| async { Error::NotFound { detail: None } })
        .method_not_allowed_fallback(|| async { Error::MethodNotAllowed })
        .layer(middleware::from_fn(move |request, next| {
            body_limit::limit_body(request_body_limit, request, next)
        }))
        .layer(middleware::from_fn(move |request, next| {
            limit_duration(request_timeout, request, next)
        }))
        .layer(middleware::from_fn(move |request, next| {
            request_log::log_request(metrics.clone(), request, next)
        }))
        .layer(middleware::from_fn_with_state(
            stopping,
            close_connection_when_stopping,
        ))
}

/// Makes clients open a new connection for their next request, which can reach another instance.
async fn close_connection_when_stopping(
    State(stopping): State<Stopping>,
    request: Request,
    next: Next,
) -> Response {
    let version = request.version();
    let mut response = next.run(request).await;
    // A response that switches protocols needs its own `Connection` header.
    if stopping.has_started() && response.status() != StatusCode::SWITCHING_PROTOCOLS {
        let close = HeaderValue::from_static("close");
        response.headers_mut().insert(header::CONNECTION, close);
        if version == Version::HTTP_10 {
            // Otherwise Hyper adds `keep-alive` for a client that asked for it.
            *response.version_mut() = version;
        }
    }
    response
}

/// Cancels a request whose response is not ready in time. The response body can take longer.
async fn limit_duration(limit: Duration, request: Request, next: Next) -> Response {
    tokio::time::timeout(limit, next.run(request))
        .await
        .unwrap_or_else(|_| Error::Timeout.into_response())
}

/// Greets the caller.
#[utoipa::path(
    get,
    path = "/",
    responses((status = 200, description = "The greeting", body = String, content_type = "text/plain; charset=utf-8")),
)]
async fn greet() -> &'static str {
    "Hello, world!"
}

#[cfg(test)]
// Test-only routes need no description.
#[expect(clippy::disallowed_methods)]
mod tests {
    use std::{
        cell::Cell,
        collections::HashSet,
        convert::Infallible,
        fmt, io,
        net::SocketAddr,
        pin::Pin,
        process::{Command, ExitCode},
        sync::{
            Arc, Mutex, Once,
            atomic::{AtomicUsize, Ordering},
        },
        task::{Context, Poll},
        time::{Duration, Instant, SystemTime},
    };

    use axum::{
        Extension, Router,
        body::{Body, Bytes, HttpBody, to_bytes},
        extract::{Path, rejection::StringRejection},
        http::{HeaderName, HeaderValue, Method, Request, Response, StatusCode, header},
        routing::{get, head, post},
    };
    use futures_util::{StreamExt, stream};
    use hyper::body::{Frame, SizeHint};
    use opentelemetry::trace::{SpanId, SpanKind, Status, TracerProvider};
    use opentelemetry_sdk::{
        error::OTelSdkResult,
        metrics::{
            InMemoryMetricExporter, SdkMeterProvider,
            data::{AggregatedMetrics, MetricData},
        },
        trace::{InMemorySpanExporter, SdkTracer, SdkTracerProvider, SpanData, SpanProcessor},
    };
    use serde_json::Value;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
        runtime::{Builder, Handle, Runtime},
        sync::{
            mpsc::{UnboundedSender, unbounded_channel},
            oneshot,
        },
    };
    use tower::ServiceExt;
    use tracing::{Instrument, Level, Subscriber, subscriber::DefaultGuard};
    use utoipa_axum::router::OpenApiRouter;
    use uuid::{Uuid, Variant, Version};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::{
        api_description,
        body_limit::EXTRACTOR_REJECTION,
        endpoints,
        error::{Error, PROBLEM_JSON, Problem},
        http_client::{Client, Limits, Request as OutgoingRequest},
        log_lines::log_lines,
        logging::{self, BackgroundWriter},
        request_log::Quiet,
        routes,
        server::Server,
        shutdown::{
            ShutdownTimes,
            StopSignal::{self, Interrupt, Terminate},
            Stopping, serve_until_stopped,
        },
        telemetry::Metrics,
        with_middleware,
    };

    /// A timeout that a test waits for.
    const SHORT: Duration = Duration::from_millis(50);
    /// A timeout that no test reaches.
    const LONG: Duration = Duration::from_secs(60);
    /// A request body limit that no test reaches.
    const LARGE: usize = 1024 * 1024;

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

    impl Buffer {
        fn subscriber(&self, level: Level) -> impl Subscriber + Send + Sync + use<> {
            self.subscriber_with_tracer(level, None)
        }

        fn subscriber_with_tracer(
            &self,
            level: Level,
            tracer: Option<SdkTracer>,
        ) -> impl Subscriber + Send + Sync + use<> {
            let writer = self.clone();
            logging::subscriber(level, move || writer.clone(), tracer)
        }
    }

    impl io::Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            io::Write::write(&mut *self.0.lock().unwrap(), bytes)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Logs {
        fn capture(level: Level) -> Self {
            let buffer = Buffer::default();
            let _guard = tracing::subscriber::set_default(buffer.subscriber(level));
            Self { buffer, _guard }
        }

        /// Also collects this thread's spans, as the program does when telemetry is on.
        fn capture_with_spans(level: Level) -> (Self, Spans) {
            let exporter = InMemorySpanExporter::default();
            let provider = SdkTracerProvider::builder()
                .with_simple_exporter(exporter.clone())
                .build();
            (Self::capture_for(level, &provider), Spans(exporter))
        }

        fn capture_for(level: Level, provider: &SdkTracerProvider) -> Self {
            let buffer = Buffer::default();
            let subscriber = buffer.subscriber_with_tracer(level, Some(provider.tracer("test")));
            let _guard = tracing::subscriber::set_default(subscriber);
            Self { buffer, _guard }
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

    /// The spans that would be exported.
    struct Spans(InMemorySpanExporter);

    impl Spans {
        /// Returns the spans that ended since the last call, in that order.
        fn take(&self) -> Vec<SpanData> {
            let spans = self.0.get_finished_spans().unwrap();
            self.0.reset();
            spans
        }

        fn take_one(&self) -> SpanData {
            let mut spans = self.take();
            assert_eq!(spans.len(), 1, "{spans:?}");
            spans.remove(0)
        }
    }

    /// The span's attributes as text, sorted by name.
    fn attributes(span: &SpanData) -> Vec<(String, String)> {
        let mut attributes: Vec<_> = span
            .attributes
            .iter()
            .map(|attribute| (attribute.key.to_string(), attribute.value.to_string()))
            .collect();
        attributes.sort_unstable();
        attributes
    }

    fn attribute(span: &SpanData, name: &str) -> Option<String> {
        let mut attributes = attributes(span).into_iter();
        attributes
            .find(|(key, _)| key == name)
            .map(|(_, value)| value)
    }

    /// The measurements that would be exported.
    struct Measured {
        provider: SdkMeterProvider,
        exporter: InMemoryMetricExporter,
    }

    /// One time series of the duration histogram.
    #[derive(Debug)]
    struct Series {
        /// Sorted by name.
        labels: Vec<(String, String)>,
        requests: u64,
        seconds: f64,
    }

    impl Series {
        fn label(&self, name: &str) -> Option<&str> {
            let label = self.labels.iter().find(|(label, _)| label == name);
            label.map(|(_, value)| value.as_str())
        }
    }

    impl Measured {
        fn start() -> Self {
            let exporter = InMemoryMetricExporter::default();
            let provider = SdkMeterProvider::builder()
                .with_periodic_exporter(exporter.clone())
                .build();
            Self { provider, exporter }
        }

        /// The shipped and the test routes, measured here.
        fn router(&self) -> Router {
            let metrics = Some(Metrics::new(&self.provider));
            test_routes_behind_middleware(SHORT, LARGE, Stopping::default(), metrics)
        }

        /// Every series of requests that the service received, sorted by its labels.
        fn series(&self) -> Vec<Series> {
            self.series_of("http.server.request.duration")
        }

        /// Every series of attempts to call an upstream, sorted by its labels.
        fn attempts(&self) -> Vec<Series> {
            self.series_of("http.client.request.duration")
        }

        /// The only series of attempts.
        fn only_attempts(&self) -> Series {
            let mut series = self.attempts();
            assert_eq!(series.len(), 1, "{series:?}");
            series.remove(0)
        }

        /// A client whose attempts are measured here.
        fn client(&self, limits: Limits) -> Client {
            Client::new(limits, Some(Metrics::new(&self.provider)))
        }

        fn series_of(&self, name: &str) -> Vec<Series> {
            self.provider.force_flush().unwrap();
            let exports = self.exporter.get_finished_metrics().unwrap();
            let Some(latest) = exports.last() else {
                return Vec::new();
            };
            let mut series: Vec<_> = latest
                .scope_metrics()
                .flat_map(|scope| scope.metrics())
                .filter(|metric| metric.name() == name)
                .flat_map(|metric| {
                    let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = metric.data()
                    else {
                        panic!("{metric:?}");
                    };
                    histogram.data_points()
                })
                .map(|point| {
                    let mut labels: Vec<_> = point
                        .attributes()
                        .map(|label| (label.key.to_string(), label.value.to_string()))
                        .collect();
                    labels.sort_unstable();
                    Series {
                        labels,
                        requests: point.count(),
                        seconds: point.sum(),
                    }
                })
                .collect();
            series.sort_by(|a, b| a.labels.cmp(&b.labels));
            series
        }
    }

    fn labels(expected: &[(&str, &str)]) -> Vec<(String, String)> {
        expected
            .iter()
            .map(|&(name, value)| (name.to_owned(), value.to_owned()))
            .collect()
    }

    thread_local! {
        static REPORT_PANICS: Cell<bool> = const { Cell::new(false) };
    }

    /// Reports this thread's panics as the program does, until dropped.
    ///
    /// Panic reporting applies to the whole process, so every other panic keeps Rust's default
    /// output. Otherwise the failure messages of other tests would be hidden.
    struct PanicReporting;

    impl PanicReporting {
        fn start() -> Self {
            static INSTALL: Once = Once::new();
            INSTALL.call_once(|| {
                let default = std::panic::take_hook();
                logging::report_panics();
                let report = std::panic::take_hook();
                std::panic::set_hook(Box::new(move |panic| {
                    if REPORT_PANICS.get() {
                        report(panic);
                    } else {
                        default(panic);
                    }
                }));
            });
            REPORT_PANICS.set(true);
            Self
        }
    }

    impl Drop for PanicReporting {
        fn drop(&mut self) {
            REPORT_PANICS.set(false);
        }
    }

    /// Checks for the file, line and column of a panic in this file.
    fn assert_location(line: &Value) {
        let location = line["location"].as_str().unwrap();
        let position = location.strip_prefix(concat!(file!(), ":")).unwrap();
        let (row, column) = position.split_once(':').unwrap();
        assert!(row.parse::<u32>().is_ok(), "{location}");
        assert!(column.parse::<u32>().is_ok(), "{location}");
    }

    /// The real routes, and others that the service does not ship, behind the real middleware.
    fn router_with_test_routes_and_limits(
        request_timeout: Duration,
        request_body_limit: usize,
        stopping: Stopping,
    ) -> Router {
        test_routes_behind_middleware(request_timeout, request_body_limit, stopping, None)
    }

    fn test_routes_behind_middleware(
        request_timeout: Duration,
        request_body_limit: usize,
        stopping: Stopping,
        metrics: Option<Metrics>,
    ) -> Router {
        with_middleware(
            request_timeout,
            request_body_limit,
            stopping.clone(),
            metrics,
            routes(stopping)
                .route(
                    "/status/{code}",
                    get(|Path(code): Path<u16>| async move { StatusCode::from_u16(code).unwrap() }),
                )
                .route(
                    "/quiet/{code}",
                    get(|Path(code): Path<u16>| async move {
                        (StatusCode::from_u16(code).unwrap(), Extension(Quiet))
                    }),
                )
                .route(
                    "/text-error",
                    get(|| async { (StatusCode::NOT_FOUND, "no page") }),
                )
                .route(
                    "/streamed-error",
                    get(|| async {
                        let chunks = stream::iter([Ok::<_, Infallible>("no page")]);
                        (StatusCode::NOT_FOUND, Body::from_stream(chunks))
                    }),
                )
                .route(
                    "/busy/{length}",
                    get(|Path(length): Path<String>| async {
                        (
                            StatusCode::SERVICE_UNAVAILABLE,
                            [
                                (header::ALLOW, "GET".to_owned()),
                                (header::RETRY_AFTER, "30".to_owned()),
                                (header::CONTENT_LENGTH, length),
                            ],
                        )
                    }),
                )
                // Describes the body that a GET would return, as a file server does.
                .route(
                    "/head-error",
                    head(|| async { (StatusCode::NOT_FOUND, [(header::CONTENT_LENGTH, "7")]) }),
                )
                .route(
                    "/slow",
                    get(|| async { std::thread::sleep(Duration::from_millis(20)) }),
                )
                .route(
                    "/sub-millisecond",
                    get(|| async { std::thread::sleep(Duration::from_micros(200)) }),
                )
                .route(
                    "/log",
                    get(|| async {
                        let nested = tracing::error_span!("nested", request_id = "nested");
                        nested.in_scope(|| tracing::error!(name = "handler", "working"));
                    }),
                )
                .route(
                    "/spans/{id}",
                    get(|| async {
                        let outer = tracing::info_span!("load order", order = 42);
                        async {
                            tracing::error!(error = "event-marker", "event-marker");
                            tokio::task::yield_now().await;
                            tracing::debug_span!("debug-marker").in_scope(|| {});
                            tracing::error_span!("query").in_scope(|| {});
                        }
                        .instrument(outer)
                        .await;
                    }),
                )
                .route(
                    "/spawn-in-span",
                    get(|| async {
                        async {
                            let task = async { tracing::error!("task log") };
                            tokio::spawn(task.instrument(tracing::Span::current()))
                                .await
                                .unwrap();
                        }
                        .instrument(tracing::info_span!("work"))
                        .await;
                    }),
                )
                .route(
                    "/spawn-in-debug-span",
                    get(|| async {
                        async {
                            let task = async { tracing::info_span!("spawned").in_scope(|| {}) };
                            tokio::spawn(task.instrument(tracing::Span::current()))
                                .await
                                .unwrap();
                        }
                        .instrument(tracing::debug_span!("internal"))
                        .await
                    }),
                )
                .route(
                    "/spawn",
                    get(|| async {
                        let task = std::future::pending::<()>();
                        tokio::spawn(task.instrument(tracing::Span::current()));
                    }),
                )
                .route(
                    "/own-ids",
                    get(|| async { [("x-request-id", "own"), ("x-correlation-id", "own")] }),
                )
                .route(
                    "/no-order",
                    get(|| async {
                        Error::NotFound {
                            detail: Some("There is no order 42.".to_owned()),
                        }
                    }),
                )
                .route("/unexpected", get(load_order))
                .route(
                    "/unexpected-boxed",
                    get(|| async {
                        let result: Result<(), Box<dyn std::error::Error + Send + Sync>> =
                            Err("secret-text".into());
                        Ok::<_, Error>(result?)
                    }),
                )
                .route(
                    "/panic",
                    get(|| async {
                        let order = 42;
                        panic!("secret-order {order} is broken");
                    }),
                )
                .route(
                    "/never",
                    get(|| async {
                        tracing::info!("waiting");
                        std::future::pending::<()>().await
                    }),
                )
                .route(
                    "/wait",
                    get(|| async {
                        tokio::time::sleep(SHORT * 3).await;
                        "waited"
                    }),
                )
                .route(
                    "/switch-protocols",
                    get(|| async {
                        let headers = [(header::CONNECTION, "upgrade"), (header::UPGRADE, "test")];
                        (StatusCode::SWITCHING_PROTOCOLS, headers)
                    }),
                )
                .route("/read-body", post(|body: String| async { body }))
                .route(
                    "/read-raw-body",
                    post(|body: Body| async { Ok::<_, Error>(to_bytes(body, usize::MAX).await?) }),
                )
                .route(
                    "/read-body-with-context",
                    post(|body: Body| async {
                        let read = to_bytes(body, usize::MAX).await;
                        Ok::<_, Error>(read.map_err(ReadOrder)?)
                    }),
                )
                .route(
                    "/read-four-bytes",
                    post(|body: Body| async { Ok::<_, Error>(to_bytes(body, 4).await?) }),
                )
                .route(
                    "/own-response/{status}",
                    post(|Path(status): Path<u16>, body: Body| async move {
                        to_bytes(body, usize::MAX).await.unwrap_err();
                        (
                            StatusCode::from_u16(status).unwrap(),
                            "chosen by the handler",
                        )
                    }),
                )
                // As long as the text of Axum's extractors, so that only the content differs.
                .route(
                    "/own-response-of-same-length",
                    post(|body: Result<String, StringRejection>| async {
                        body.unwrap_err();
                        let text = "x".repeat(EXTRACTOR_REJECTION.len());
                        (StatusCode::PAYLOAD_TOO_LARGE, text)
                    }),
                )
                .route(
                    "/slow-download",
                    get(|| async {
                        let chunks = stream::once(async {
                            tokio::time::sleep(SHORT * 3).await;
                            Ok::<_, Infallible>("downloaded")
                        });
                        Body::from_stream(chunks)
                    }),
                ),
        )
    }

    /// An error with a cause.
    #[derive(Debug)]
    struct Caused(&'static str, Option<Box<Caused>>);

    impl fmt::Display for Caused {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.0)
        }
    }

    impl std::error::Error for Caused {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.1.as_deref().map(|cause| cause as _)
        }
    }

    /// Adds context to an error from reading a body.
    #[derive(Debug)]
    struct ReadOrder(axum::Error);

    impl fmt::Display for ReadOrder {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("cannot read order")
        }
    }

    impl std::error::Error for ReadOrder {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.0)
        }
    }

    async fn load_order() -> Result<(), Error> {
        let refused = Caused("secret-host refused", None);
        let unread = Caused("cannot read row", Some(Box::new(refused)));
        Err(Caused("cannot load order", Some(Box::new(unread))))?
    }

    /// The shipped routes, with limits that no test reaches.
    fn router() -> Router {
        super::router(LONG, LARGE, Stopping::default(), None)
    }

    fn router_with_test_routes() -> Router {
        router_with_test_routes_and_limits(LONG, LARGE, Stopping::default())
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

    /// The duration on a request line, checked to be a number with up to three decimals. It is 0
    /// for a request that takes less than a microsecond.
    fn duration_ms(line: &Value) -> f64 {
        let number = &line["duration_ms"];
        assert!(number.is_f64(), "{line}");
        let decimals = number.to_string().split_once('.').unwrap().1.len();
        assert!(decimals <= 3, "{line}");
        number.as_f64().unwrap()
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
    async fn liveness_and_readiness_return_ok_as_json_with_both_ids() {
        let _logs = Logs::capture(Level::INFO);

        for path in ["/livez", "/readyz"] {
            let response = send(router(), request("GET", path)).await;

            assert_eq!(response.status(), StatusCode::OK, "{path}");
            assert_eq!(header(&response, "content-type"), "application/json");
            assert_generated(header(&response, "x-request-id"));
            assert_generated(header(&response, "x-correlation-id"));
            let body = to_bytes(response.into_body(), 1024).await.unwrap();
            assert_eq!(body, r#"{"status":"ok"}"#, "{path}");
        }
    }

    #[tokio::test]
    async fn every_request_logs_one_line() {
        let logs = Logs::capture(Level::INFO);
        let code = Some("/status/{code}");

        for (method, path, logged_method, route, status, level) in [
            ("GET", "/", "GET", Some("/"), 200, "INFO"),
            ("GET", "/unknown", "GET", None, 404, "INFO"),
            ("POST", "/", "POST", Some("/"), 405, "INFO"),
            // Made up by the client, so not logged.
            ("BREW", "/", "_OTHER", Some("/"), 405, "INFO"),
            ("get", "/unknown", "_OTHER", None, 404, "INFO"),
            ("GET", "/status/302", "GET", code, 302, "INFO"),
            ("GET", "/status/499", "GET", code, 499, "INFO"),
            ("GET", "/status/500", "GET", code, 500, "ERROR"),
            ("GET", "/status/503", "GET", code, 503, "ERROR"),
            ("GET", "/status/599", "GET", code, 599, "ERROR"),
            ("GET", "/status/600", "GET", code, 600, "INFO"),
        ] {
            let response = send(router_with_test_routes(), request(method, path)).await;

            // The body has not been read, so the line does not wait for it to be sent.
            let line = logs.take_one();
            assert_eq!(response.status(), status);
            assert_eq!(line["level"], level, "{line}");
            assert_eq!(line["message"], "http request");
            assert_eq!(line["http_request_method"], logged_method, "{line}");
            // Absent, not null, if no route matches.
            assert_eq!(line.get("http_route"), route.map(Value::from).as_ref());
            for replaced in ["path", "method", "status"] {
                assert!(line.get(replaced).is_none(), "{line}");
            }
            assert_eq!(line["http_response_status_code"], status);
            duration_ms(&line);
        }
    }

    #[tokio::test]
    async fn successful_health_checks_log_one_line_at_debug() {
        for path in ["/livez", "/readyz"] {
            for method in ["GET", "HEAD"] {
                let logs = Logs::capture(Level::DEBUG);
                let response = send(router(), request(method, path)).await;

                let line = logs.take_one();
                assert_eq!(response.status(), StatusCode::OK, "{method} {path}");
                assert_eq!(line["level"], "DEBUG", "{line}");
                assert_eq!(line["message"], "http request");
                assert_eq!(line["http_request_method"], method);
                assert_eq!(line["http_route"], path);
                assert_eq!(line["http_response_status_code"], 200);
                duration_ms(&line);
                drop(logs);

                let logs = Logs::capture(Level::INFO);
                send(router(), request(method, path)).await;

                assert_eq!(logs.take(), Vec::<Value>::new());
            }
        }
    }

    #[tokio::test]
    async fn a_quiet_response_with_an_error_status_keeps_its_level() {
        let logs = Logs::capture(Level::DEBUG);

        for (status, level) in [(200, "DEBUG"), (404, "INFO"), (503, "ERROR")] {
            let request = request("GET", &format!("/quiet/{status}"));
            send(router_with_test_routes(), request).await;

            let line = logs.take_one();
            assert_eq!(line["http_response_status_code"], status);
            assert_eq!(line["level"], level, "{line}");
        }
    }

    /// The shipped and the test routes, after the service has been told to stop.
    fn stopping_router(request_timeout: Duration) -> Router {
        let stopping = Stopping::default();
        let router = router_with_test_routes_and_limits(request_timeout, LARGE, stopping.clone());
        // Afterwards, because the router must notice the change.
        stopping.start();
        router
    }

    #[tokio::test]
    async fn a_stopping_service_is_alive_but_not_ready() {
        let logs = Logs::capture(Level::INFO);

        let live = send(stopping_router(LONG), request("GET", "/livez")).await;
        assert_eq!(live.status(), StatusCode::OK);
        assert_eq!(logs.take(), Vec::<Value>::new());

        let ready = send(stopping_router(LONG), request("GET", "/readyz")).await;
        let line = logs.take_one();
        assert_eq!(line["level"], "INFO", "{line}");
        assert_eq!(line["message"], "http request");
        assert_eq!(line["http_route"], "/readyz");
        assert_eq!(line["http_response_status_code"], 503);
        assert!(line.get("error").is_none(), "{line}");
        let body = error_body(ready, 503, "Service Unavailable").await;
        assert_eq!(body["detail"], "the service is shutting down");
    }

    #[tokio::test]
    async fn other_server_errors_of_a_stopping_service_are_logged_at_error() {
        let logs = Logs::capture(Level::INFO);

        for (path, status) in [
            ("/status/503", 503),
            ("/quiet/503", 503),
            ("/unexpected", 500),
            ("/never", 503),
        ] {
            send(stopping_router(SHORT), request("GET", path)).await;

            let lines = logs.take();
            let line = lines.last().unwrap();
            assert_eq!(line["http_response_status_code"], status, "{line}");
            assert_eq!(line["level"], "ERROR", "{line}");
        }
    }

    #[tokio::test]
    async fn only_a_stopping_service_asks_clients_to_close_their_connections() {
        let _logs = Logs::capture(Level::INFO);

        for (method, path) in [
            ("GET", "/"),
            ("GET", "/livez"),
            ("GET", "/readyz"),
            ("GET", "/unknown"),
            ("POST", "/"),
            ("GET", "/never"),
            ("GET", "/panic"),
        ] {
            let router = router_with_test_routes_and_limits(SHORT, LARGE, Stopping::default());
            let response = send(router, request(method, path)).await;
            assert!(!response.headers().contains_key("connection"), "{path}");

            let response = send(stopping_router(SHORT), request(method, path)).await;
            assert_eq!(header(&response, "connection"), "close", "{path}");
        }
    }

    #[tokio::test]
    async fn a_stopping_service_can_still_switch_protocols() {
        let _logs = Logs::capture(Level::INFO);

        let response = send(stopping_router(LONG), request("GET", "/switch-protocols")).await;

        assert_eq!(header(&response, "connection"), "upgrade");
    }

    #[tokio::test]
    async fn rejected_health_checks_are_logged_at_info() {
        let logs = Logs::capture(Level::INFO);

        for path in ["/livez", "/readyz"] {
            let response = send(router(), request("POST", path)).await;

            let line = logs.take_one();
            assert_eq!(line["level"], "INFO", "{line}");
            assert_eq!(line["http_route"], path);
            assert_eq!(line["http_response_status_code"], 405);
            assert_eq!(header(&response, "allow"), "GET,HEAD");
            error_body(response, 405, "Method Not Allowed").await;
        }
    }

    #[tokio::test]
    async fn duration_covers_the_handler() {
        let logs = Logs::capture(Level::INFO);

        send(router_with_test_routes(), request("GET", "/slow")).await;

        let line = logs.take_one();
        let duration = duration_ms(&line);
        assert!((20.0..10_000.0).contains(&duration), "{line}");
    }

    #[tokio::test]
    async fn a_request_faster_than_a_millisecond_does_not_have_a_duration_of_zero() {
        let logs = Logs::capture(Level::INFO);

        send(
            router_with_test_routes(),
            request("GET", "/sub-millisecond"),
        )
        .await;

        let line = logs.take_one();
        assert!(duration_ms(&line) >= 0.2, "{line}");
    }

    #[test]
    fn the_log_level_applies_to_libraries() {
        for (level, logged) in [(Level::TRACE, true), (Level::DEBUG, false)] {
            let logs = Logs::capture(level);

            // As a library would, because no request here makes one log only at `TRACE`.
            tracing::trace!(target: "hyper_util::client::legacy::pool", "library");

            assert_eq!(logs.take().len(), usize::from(logged), "{level}");
        }
    }

    #[test]
    fn the_opentelemetry_librarys_own_lines_are_hidden_at_every_level() {
        let logs = Logs::capture(Level::TRACE);

        // As the library logs a failed export, if its `internal-logs` feature is on.
        tracing::error!(target: "opentelemetry_sdk", "BatchSpanProcessor.ExportError");
        tracing::warn!(target: "opentelemetry-otlp", "Export.Failed.NonRetryable");
        tracing::debug!(target: "opentelemetry", "library");

        assert_eq!(logs.take(), Vec::<Value>::new());
    }

    #[test]
    fn a_target_that_only_starts_like_the_opentelemetry_library_is_not_hidden() {
        let (logs, spans) = Logs::capture_with_spans(Level::INFO);

        tracing::info_span!(target: "opentelemetry_demo", "load order").in_scope(|| {
            tracing::info!(target: "opentelemetry_demo", "loaded");
        });

        assert_eq!(logs.take_one()["message"], "loaded");
        assert_eq!(spans.take_one().name, "load order");
    }

    #[tokio::test]
    async fn query_headers_and_body_are_not_logged() {
        for level in [
            Level::ERROR,
            Level::WARN,
            Level::INFO,
            Level::DEBUG,
            Level::TRACE,
        ] {
            let logs = Logs::capture(level);

            for (path, body, status) in [
                ("/read-body", &b"body-marker"[..], 200),
                ("/read-body", b"body-marker\xff", 400),
                ("/unknown", b"body-marker", 404),
                ("/", b"body-marker", 405),
                ("/read-four-bytes", b"body-marker", 500),
            ] {
                let request = Request::post(format!("{path}?token=query-marker"))
                    .header(header::AUTHORIZATION, "header-marker")
                    .body(Body::from(body))
                    .unwrap();

                let response = send(router_with_test_routes(), request).await;

                assert_eq!(response.status(), status, "{path}");
                let lines = logs.take();
                let logged = level >= Level::INFO || status == 500;
                let request_line = lines.iter().find(|line| line["message"] == "http request");
                assert_eq!(request_line.is_some(), logged, "{level} {path}: {lines:?}");
                if let Some(line) = request_line {
                    let route = (path != "/unknown").then(|| Value::from(path));
                    assert_eq!(line.get("http_route"), route.as_ref());
                }
                for line in lines {
                    assert!(!line.to_string().contains("marker"), "{level}: {line}");
                }
            }
        }
    }

    /// A path or a method can hold personal data, so none reaches a line or a span, not even
    /// one of a library.
    #[tokio::test]
    async fn no_path_or_method_of_a_client_or_to_an_upstream_is_logged_or_traced() {
        let (logs, spans) = Logs::capture_with_spans(Level::TRACE);
        let unavailable = ResponseTemplate::new(503);
        let upstream = upstream_in_turn(unavailable, ResponseTemplate::new(200)).await;
        let answering = format!("http://{}/upstream-marker", upstream.address());
        let closing = raw_upstream("", Then::Close).await;
        let failing = format!("http://{closing}/upstream-marker");

        for (method, path, status) in [
            ("GET", "/path-marker", 404),
            ("method-marker", "/", 405),
            // Axum rejects the parameter, and would log why, with its text.
            ("GET", "/status/path-marker", 400),
        ] {
            let response = send(router_with_test_routes(), request(method, path)).await;
            assert_eq!(response.status(), status, "{method} {path}");
        }
        for (url, status) in [(answering, 200), (failing, 502)] {
            let router = router_calling(Client::new(Limits::default(), None), &url);
            let response = send(router, request("GET", "/any")).await;
            assert_eq!(response.status(), status, "{url}");
        }

        let lines = logs.take();
        for line in &lines {
            assert!(!line.to_string().contains("marker"), "{line}");
        }
        // Otherwise no line of a library would be checked.
        let from_library =
            |line: &Value| line["logger"].as_str().unwrap().starts_with("hyper_util");
        assert!(lines.iter().any(from_library), "{lines:?}");
        let spans = spans.take();
        assert!(!client_spans(&spans).is_empty());
        for span in spans {
            assert!(!format!("{span:?}").contains("marker"), "{span:?}");
        }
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
        assert_eq!(line["message"], "http request");
        assert_eq!(line["http_request_method"], "GET");
        assert_eq!(line["http_route"], "/never");
        duration_ms(line);
        assert!(line.get("http_response_status_code").is_none(), "{line}");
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
    async fn every_request_has_one_server_span_with_the_standard_attributes() {
        let (logs, spans) = Logs::capture_with_spans(Level::ERROR);

        let mut request = request("GET", "/spans/42?token=query-marker");
        request
            .headers_mut()
            .insert("x-correlation-id", HeaderValue::from_static("checkout-42"));
        let response = send(router_with_test_routes(), request).await;

        let span = spans.take().pop().unwrap();
        assert_eq!(span.name, "GET /spans/{id}");
        assert_eq!(span.span_kind, SpanKind::Server);
        assert_eq!(span.parent_span_id, SpanId::INVALID);
        assert_eq!(span.status, Status::Unset);
        assert_eq!(
            attributes(&span),
            [
                ("correlation_id", "checkout-42"),
                ("http.request.method", "GET"),
                ("http.response.status_code", "200"),
                ("http.route", "/spans/{id}"),
                ("network.protocol.version", "1.1"),
                ("request_id", header(&response, "x-request-id")),
                ("url.scheme", "http"),
            ]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
        );
        // The span's own fields must not reach the log lines.
        let line = logs.take_one();
        assert_eq!(line["message"], "event-marker");
        assert!(!line.to_string().contains("otel"), "{line}");
    }

    #[tokio::test]
    async fn a_span_has_a_route_only_if_one_matches_and_a_method_only_if_it_is_known() {
        let (_logs, spans) = Logs::capture_with_spans(Level::INFO);

        for (method, path, name, recorded, route) in [
            ("GET", "/unknown/42", "GET", "GET", None),
            ("POST", "/", "POST /", "POST", Some("/")),
            ("QUERY", "/", "QUERY /", "QUERY", Some("/")),
            ("BREW", "/", "HTTP /", "_OTHER", Some("/")),
            ("get", "/unknown", "HTTP", "_OTHER", None),
        ] {
            send(router(), request(method, path)).await;

            let span = spans.take_one();
            let value = |name| attribute(&span, name);
            assert_eq!(span.name, name);
            assert_eq!(value("http.request.method").unwrap(), recorded);
            assert_eq!(value("http.route").as_deref(), route, "{method} {path}");
            assert_eq!(value("http.request.method_original"), None);
            assert_eq!(value("url.path"), None);
        }
    }

    /// A client chooses both, so they could fill the logs, and the memory of waiting spans.
    #[tokio::test]
    async fn a_long_path_and_method_change_neither_the_line_nor_the_span() {
        let (logs, spans) = Logs::capture_with_spans(Level::INFO);
        let mut sent = Vec::new();

        for (method, path) in [
            ("X".to_owned(), "/x".to_owned()),
            ("X".repeat(100_000), format!("/{}", "x".repeat(20_000))),
        ] {
            send(router(), request(&method, &path)).await;

            let mut line = logs.take_one();
            // Differ between any two requests.
            for name in [
                "timestamp",
                "duration_ms",
                "request_id",
                "correlation_id",
                "trace_id",
                "span_id",
            ] {
                assert!(line.as_object_mut().unwrap().remove(name).is_some());
            }
            let span = spans.take_one();
            let mut kept = attributes(&span);
            kept.retain(|(name, _)| !["request_id", "correlation_id"].contains(&name.as_str()));
            sent.push((line, span.name, kept));
        }

        assert_eq!(sent[0], sent[1]);
    }

    #[tokio::test]
    async fn only_server_errors_and_cancelled_requests_are_errors_in_a_trace() {
        let (_logs, spans) = Logs::capture_with_spans(Level::INFO);
        let router = router_with_test_routes_and_limits(SHORT, LARGE, Stopping::default());

        for (path, status, error) in [
            ("/", 200, None),
            ("/status/302", 302, None),
            ("/unknown", 404, None),
            ("/status/499", 499, None),
            ("/status/500", 500, Some("500")),
            ("/unexpected", 500, Some("500")),
            ("/panic", 500, Some("500")),
            // Takes too long.
            ("/never", 503, Some("503")),
            ("/status/600", 600, None),
        ] {
            send(router.clone(), request("GET", path)).await;

            let span = spans.take_one();
            assert_eq!(
                attribute(&span, "http.response.status_code").unwrap(),
                status.to_string()
            );
            assert_eq!(attribute(&span, "error.type").as_deref(), error, "{path}");
            let expected = error.map_or(Status::Unset, |_| Status::error(""));
            assert_eq!(span.status, expected, "{path}");
            assert!(!format!("{span:?}").contains("secret"), "{span:?}");
        }

        // The server drops a request whose client has gone, or that a shutdown cuts off.
        tokio::select! {
            biased;
            _ = send(router, request("GET", "/never")) => unreachable!(),
            () = std::future::ready(()) => {}
        }
        let span = spans.take_one();
        assert_eq!(span.name, "GET /never");
        assert_eq!(attribute(&span, "http.response.status_code"), None);
        assert_eq!(attribute(&span, "error.type").unwrap(), "cancelled");
        assert_eq!(span.status, Status::error(""));
    }

    #[tokio::test]
    async fn spans_of_a_handler_are_in_the_trace_of_its_request_without_log_events() {
        for level in [Level::ERROR, Level::TRACE] {
            let (logs, spans) = Logs::capture_with_spans(level);

            send(router_with_test_routes(), request("GET", "/spans/42")).await;

            let lines = logs.take();
            assert!(lines.iter().any(|line| line["message"] == "event-marker"));
            let spans = spans.take();
            let names: Vec<_> = spans.iter().map(|span| &*span.name).collect();
            assert_eq!(names, ["query", "load order", "GET /spans/{id}"], "{level}");
            let [query, load, server] = &spans[..] else {
                unreachable!()
            };
            assert_eq!(query.parent_span_id, load.span_context.span_id());
            assert_eq!(load.parent_span_id, server.span_context.span_id());
            for span in &spans {
                assert_eq!(span.span_context.trace_id(), server.span_context.trace_id());
                // Only log events have the marker.
                assert_eq!(span.events.len(), 0);
                assert_eq!(span.status, Status::Unset);
                assert!(!format!("{span:?}").contains("marker"), "{span:?}");
            }
            // Nothing is added to what the handler wrote.
            assert_eq!(attributes(load), [("order".to_owned(), "42".to_owned())]);
            assert_eq!(attributes(query), []);
        }
    }

    #[tokio::test]
    async fn every_request_starts_a_trace_of_its_own() {
        let (_logs, spans) = Logs::capture_with_spans(Level::INFO);

        for _ in 0..2 {
            send(router(), request("GET", "/")).await;
        }

        let spans = spans.take();
        assert_eq!(spans.len(), 2);
        assert_ne!(
            spans[0].span_context.trace_id(),
            spans[1].span_context.trace_id()
        );
    }

    #[tokio::test]
    async fn a_span_ends_with_its_response_although_a_task_still_holds_it() {
        let (_logs, spans) = Logs::capture_with_spans(Level::INFO);

        send(router_with_test_routes(), request("GET", "/spawn")).await;

        assert_eq!(spans.take_one().name, "GET /spawn");
    }

    #[tokio::test]
    async fn health_checks_have_no_span_and_neither_does_what_they_call() {
        let (logs, spans) = Logs::capture_with_spans(Level::TRACE);
        let check =
            || async { tracing::error_span!("check").in_scope(|| tracing::info!("checked")) };
        let checks = Router::new()
            .route("/livez", get(check))
            .route("/readyz", get(check));
        let checks = with_middleware(LONG, LARGE, Stopping::default(), None, checks);

        for router in [router(), stopping_router(LONG), checks] {
            for path in ["/livez", "/readyz"] {
                for method in ["GET", "HEAD", "POST"] {
                    send(router.clone(), request(method, path)).await;
                }
            }
        }

        assert!(spans.take().is_empty());
        assert!(logs.take().iter().any(|line| line["message"] == "checked"));
    }

    /// Its span is less severe than some levels, but the task has no other link to the request.
    #[tokio::test]
    async fn a_line_from_a_task_that_continues_a_span_has_both_ids() {
        for level in [Level::ERROR, Level::INFO, Level::TRACE] {
            let without_telemetry = Logs::capture(level);
            check(&without_telemetry).await;
            drop(without_telemetry);

            let (with_telemetry, _spans) = Logs::capture_with_spans(level);
            check(&with_telemetry).await;
        }

        async fn check(logs: &Logs) {
            let response = send(router_with_test_routes(), request("GET", "/spawn-in-span")).await;

            let lines = logs.take();
            let line = lines.iter().find(|line| line["message"] == "task log");
            let line = line.expect("the task should log");
            for (name, field) in [
                ("x-request-id", "request_id"),
                ("x-correlation-id", "correlation_id"),
            ] {
                assert_eq!(line[field], header(&response, name), "{line}");
            }
        }
    }

    #[tokio::test]
    async fn client_errors_server_errors_and_cancelled_requests_are_measured_apart() {
        let _logs = Logs::capture(Level::INFO);

        for (path, status, error) in [
            ("/status/404", "404", None),
            ("/status/500", "500", Some("500")),
            // Takes too long.
            ("/never", "503", Some("503")),
        ] {
            let measured = Measured::start();

            send(measured.router(), request("GET", path)).await;

            let route = path.replace("404", "{code}").replace("500", "{code}");
            let mut expected = vec![
                ("http.request.method", "GET"),
                ("http.response.status_code", status),
                ("http.route", &route),
                ("url.scheme", "http"),
            ];
            expected.extend(error.map(|error| ("error.type", error)));
            expected.sort_unstable();
            let [series] = &measured.series()[..] else {
                panic!("{path}");
            };
            assert_eq!(series.labels, labels(&expected), "{path}");
        }

        // The server drops a request whose client has gone, or that a shutdown cuts off.
        let measured = Measured::start();
        tokio::select! {
            biased;
            _ = send(measured.router(), request("GET", "/never")) => unreachable!(),
            () = std::future::ready(()) => {}
        }
        let [series] = &measured.series()[..] else {
            panic!("the cancelled request should be measured");
        };
        assert_eq!(
            series.labels,
            labels(&[
                ("error.type", "cancelled"),
                ("http.request.method", "GET"),
                ("http.route", "/never"),
                ("url.scheme", "http"),
            ])
        );
    }

    #[tokio::test]
    async fn unknown_paths_and_methods_do_not_add_time_series() {
        let _logs = Logs::capture(Level::INFO);
        let measured = Measured::start();

        for (method, path) in [
            ("BREW", "/unknown/1?token=secret"),
            ("WHEN", "/unknown/2"),
            ("BREW", "/unknown/3"),
        ] {
            send(measured.router(), request(method, path)).await;
        }

        let [series] = &measured.series()[..] else {
            panic!("{:?}", measured.series());
        };
        assert_eq!(series.requests, 3);
        assert_eq!(
            series.labels,
            labels(&[
                ("http.request.method", "_OTHER"),
                ("http.response.status_code", "404"),
                ("url.scheme", "http"),
            ])
        );
    }

    #[tokio::test]
    async fn health_checks_are_not_measured() {
        let _logs = Logs::capture(Level::INFO);
        let measured = Measured::start();

        for path in ["/livez", "/readyz"] {
            for method in ["GET", "HEAD", "POST"] {
                send(measured.router(), request(method, path)).await;
            }
        }

        let series = measured.series();
        assert!(series.is_empty(), "{series:?}");
    }

    #[tokio::test]
    async fn a_measured_duration_is_in_seconds_and_covers_the_handler() {
        let _logs = Logs::capture(Level::INFO);
        let measured = Measured::start();

        // Answered when the request timeout expires.
        send(measured.router(), request("GET", "/never")).await;

        let seconds = measured.series()[0].seconds;
        assert!(seconds >= SHORT.as_secs_f64(), "{seconds}");
        assert!(seconds < LONG.as_secs_f64(), "{seconds}");
    }

    const TRACE_ID: &str = "4bf92f3577b34da6a3ce929d0e0e4736";
    const PARENT_ID: &str = "00f067aa0ba902b7";

    fn traced_request(path: &str, headers: &[(&str, &str)]) -> Request<Body> {
        let mut request = Request::get(path);
        for &(name, value) in headers {
            request = request.header(name, value);
        }
        request.body(Body::empty()).unwrap()
    }

    fn is_hex_of_length(value: &Value, length: usize) -> bool {
        value.as_str().is_some_and(|text| {
            text.len() == length && text.bytes().all(|b| b"0123456789abcdef".contains(&b))
        })
    }

    #[tokio::test]
    async fn an_invalid_or_repeated_traceparent_starts_a_new_trace() {
        let (logs, spans) = Logs::capture_with_spans(Level::INFO);
        let valid = format!("00-{TRACE_ID}-{PARENT_ID}-01");
        let invalid = [
            "",
            "garbage",
            "00-1-1-01",
            &format!("00-{TRACE_ID}-{PARENT_ID}"),
            &format!("00-{TRACE_ID}-{PARENT_ID}-1"),
            &format!("00-{TRACE_ID}-{PARENT_ID}-01-extra"),
            &format!("00-{}-{PARENT_ID}-01", &TRACE_ID[1..]),
            &format!("00-+{}-{PARENT_ID}-01", &TRACE_ID[1..]),
            &format!("00-{TRACE_ID}-{}-01", &PARENT_ID[1..]),
            &format!("00-{}-{PARENT_ID}-01", "0".repeat(32)),
            &format!("00-{TRACE_ID}-{}-01", "0".repeat(16)),
            &format!("00-{}-{PARENT_ID}-01", TRACE_ID.to_uppercase()),
            &format!("0-{TRACE_ID}-{PARENT_ID}-01"),
            &format!("ff-{TRACE_ID}-{PARENT_ID}-01"),
            &format!("0A-{TRACE_ID}-{PARENT_ID}-01"),
            &format!("00-{TRACE_ID}-{PARENT_ID}-01-"),
        ]
        .map(|value| vec![("traceparent", value.to_owned())]);
        let repeated = vec![("traceparent", valid.clone()), ("traceparent", valid)];

        for headers in invalid.into_iter().chain([repeated, Vec::new()]) {
            let headers: Vec<_> = headers.iter().map(|(n, v)| (*n, v.as_str())).collect();

            let response = send(router(), traced_request("/", &headers)).await;

            assert_eq!(response.status(), 200, "{headers:?}");
            let span = spans.take_one();
            assert_ne!(span.span_context.trace_id().to_string(), TRACE_ID);
            assert_eq!(span.parent_span_id, SpanId::INVALID, "{headers:?}");
            logs.take();
        }
    }

    #[tokio::test]
    async fn a_traceparent_of_a_later_version_is_continued() {
        let (_logs, spans) = Logs::capture_with_spans(Level::INFO);
        let parent = format!("01-{TRACE_ID}-{PARENT_ID}-01-extra");

        send(router(), traced_request("/", &[("traceparent", &parent)])).await;

        assert_eq!(
            spans.take_one().span_context.trace_id().to_string(),
            TRACE_ID
        );
    }

    #[tokio::test]
    async fn an_unsampled_request_has_no_span_but_has_the_ids_and_is_measured() {
        let (logs, spans) = Logs::capture_with_spans(Level::TRACE);
        let measured = Measured::start();
        let parent = format!("00-{TRACE_ID}-{PARENT_ID}-00");

        let request = traced_request("/spans/42", &[("traceparent", &parent)]);
        send(measured.router(), request).await;

        assert!(spans.take().is_empty());
        for line in logs.take() {
            assert_eq!(line["trace_id"], TRACE_ID, "{line}");
            assert!(is_hex_of_length(&line["span_id"], 16), "{line}");
            assert_ne!(line["span_id"], PARENT_ID, "{line}");
        }
        assert_eq!(measured.series().len(), 1);
    }

    /// The task captures the current span, so a span that is not exported must never be it.
    #[tokio::test]
    async fn a_task_spawned_in_a_less_severe_span_stays_in_the_trace_of_its_request() {
        for level in [Level::INFO, Level::DEBUG, Level::TRACE] {
            for (flags, names) in [
                ("00", &[][..]),
                ("01", &["spawned", "GET /spawn-in-debug-span"]),
            ] {
                let (_logs, spans) = Logs::capture_with_spans(level);
                let parent = format!("00-{TRACE_ID}-{PARENT_ID}-{flags}");
                let request = traced_request("/spawn-in-debug-span", &[("traceparent", &parent)]);

                send(router_with_test_routes(), request).await;

                let spans = spans.take();
                let exported: Vec<_> = spans.iter().map(|span| &*span.name).collect();
                assert_eq!(exported, names, "{level} {flags}");
                if let [task, server] = &spans[..] {
                    assert_eq!(
                        task.parent_span_id,
                        server.span_context.span_id(),
                        "{level}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn every_line_of_a_traced_request_has_the_ids_of_its_span() {
        let _reporting = PanicReporting::start();
        for level in [Level::ERROR, Level::TRACE] {
            let (logs, spans) = Logs::capture_with_spans(level);

            // Lines from a span inside the request, from a task, and from a panic.
            for path in ["/spans/42", "/spawn-in-span", "/panic"] {
                send(router_with_test_routes(), request("GET", path)).await;

                let server = spans.take().pop().unwrap().span_context;
                let text = String::from_utf8(logs.buffer.0.lock().unwrap().clone()).unwrap();
                let lines = logs.take();
                assert!(!lines.is_empty(), "{path}");
                for line in &lines {
                    assert_eq!(line["trace_id"], server.trace_id().to_string(), "{line}");
                    assert_eq!(line["span_id"], server.span_id().to_string(), "{line}");
                }
                // Parsing hides a key that is there twice.
                for line in text.lines() {
                    for name in ["\"trace_id\":", "\"span_id\":"] {
                        assert_eq!(line.matches(name).count(), 1, "{line}");
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn lines_have_no_trace_ids_without_telemetry_or_for_health_checks_or_outside_requests() {
        let parent = format!("00-{TRACE_ID}-{PARENT_ID}-01");
        let without_ids = |lines: Vec<Value>| {
            assert!(!lines.is_empty());
            for line in lines {
                assert!(line.get("trace_id").is_none(), "{line}");
                assert!(line.get("span_id").is_none(), "{line}");
            }
        };

        let logs = Logs::capture(Level::TRACE);
        send(router(), traced_request("/", &[("traceparent", &parent)])).await;
        without_ids(logs.take());
        drop(logs);

        let (logs, spans) = Logs::capture_with_spans(Level::TRACE);
        for path in ["/livez", "/readyz"] {
            send(router(), traced_request(path, &[("traceparent", &parent)])).await;
        }
        tracing::info!("outside");
        without_ids(logs.take());
        assert!(spans.take().is_empty());
    }

    #[tokio::test]
    async fn tracing_does_not_change_an_error_response() {
        let (_logs, _spans) = Logs::capture_with_spans(Level::INFO);
        let parent = format!("00-{TRACE_ID}-{PARENT_ID}-01");

        let request = traced_request("/unknown", &[("traceparent", &parent)]);
        let response = send(router(), request).await;

        let mut names: Vec<_> = response
            .headers()
            .keys()
            .map(|name| name.as_str())
            .collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "content-length",
                "content-type",
                "x-correlation-id",
                "x-request-id"
            ]
        );
        let body = error_body(response, 404, "Not Found").await;
        assert_eq!(field_names(&body), ["request_id", "status", "title"]);
    }

    #[tokio::test]
    async fn tracestate_is_one_list_and_is_dropped_if_too_long() {
        let (_logs, spans) = Logs::capture_with_spans(Level::INFO);
        let parent = format!("00-{TRACE_ID}-{PARENT_ID}-01");
        let members: Vec<_> = (0..200).map(|number| format!("v{number}=a")).collect();
        let long = members.join(",");

        for (states, expected) in [
            (vec!["a=1", "b=2"], "a=1,b=2"),
            // The library rejects a system ID of 14 characters, although W3C allows it, and an
            // entry without a value. Neither takes the others with it.
            (vec!["a=1,t@abcdefghijklm=2"], "a=1,t@abcdefghijklm=2"),
            (vec!["a=1, t@abcdefghijklmn=2 , c=3"], "a=1,c=3"),
            (vec!["broken,b=2"], "b=2"),
            (vec![long.as_str()], ""),
        ] {
            let mut headers = vec![("traceparent", parent.as_str())];
            headers.extend(states.iter().map(|&state| ("tracestate", state)));

            send(router(), traced_request("/", &headers)).await;

            let span = spans.take_one();
            assert_eq!(span.span_context.trace_id().to_string(), TRACE_ID);
            assert_eq!(span.span_context.trace_state().header(), expected);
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
            let requests = lines
                .iter()
                .filter(|line| line["message"] == "http request");
            assert_eq!(requests.count(), 1, "{lines:?}");
            for line in lines {
                assert_eq!(line["correlation_id"], id);
                assert!(!line.to_string().contains(MARKER), "{line}");
            }
        }
    }

    /// Checks everything error responses have in common, and returns the body.
    async fn error_body(response: Response<Body>, status: u16, title: &str) -> Value {
        assert_eq!(response.status(), status);
        assert_eq!(
            header(&response, "content-type"),
            "application/problem+json"
        );
        assert_generated(header(&response, "x-correlation-id"));
        let request_id = header(&response, "x-request-id").to_owned();
        let length = header(&response, "content-length").to_owned();

        let body = to_bytes(response.into_body(), 1024).await.unwrap();

        assert_eq!(length, body.len().to_string());
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["title"], title);
        assert_eq!(body["status"], status);
        assert_eq!(body["request_id"], request_id);
        body
    }

    fn field_names(body: &Value) -> Vec<&str> {
        let mut names: Vec<_> = body
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        names.sort_unstable();
        names
    }

    #[tokio::test]
    async fn unknown_paths_and_wrong_methods_return_the_error_format() {
        let _logs = Logs::capture(Level::INFO);

        let response = send(router(), request("GET", "/unknown")).await;
        let body = error_body(response, 404, "Not Found").await;
        assert_eq!(field_names(&body), ["request_id", "status", "title"]);

        let response = send(router(), request("POST", "/")).await;
        assert_eq!(header(&response, "allow"), "GET,HEAD");
        let body = error_body(response, 405, "Method Not Allowed").await;
        assert_eq!(field_names(&body), ["request_id", "status", "title"]);
    }

    #[tokio::test]
    async fn a_bare_error_status_returns_the_error_format() {
        let logs = Logs::capture(Level::INFO);

        for (status, title) in [
            (400, "Bad Request"),
            (404, "Not Found"),
            (500, "Internal Server Error"),
            (503, "Service Unavailable"),
        ] {
            let request = request("GET", &format!("/status/{status}"));
            let response = send(router_with_test_routes(), request).await;

            let line = logs.take_one();
            assert_eq!(line["http_response_status_code"], status);
            assert!(line.get("error").is_none(), "{line}");
            let body = error_body(response, status, title).await;
            assert_eq!(field_names(&body), ["request_id", "status", "title"]);
        }
    }

    #[tokio::test]
    async fn an_error_response_with_a_body_is_unchanged() {
        let _logs = Logs::capture(Level::INFO);

        for (method, path, content_type, length, body) in [
            (
                "GET",
                "/text-error",
                Some("text/plain; charset=utf-8"),
                Some("7"),
                "no page",
            ),
            ("GET", "/streamed-error", None, None, "no page"),
            ("HEAD", "/head-error", None, Some("7"), ""),
        ] {
            let response = send(router_with_test_routes(), request(method, path)).await;

            assert_eq!(response.status(), 404, "{path}");
            let value = |name| response.headers().get(name).map(|v| v.to_str().unwrap());
            assert_eq!(value(header::CONTENT_TYPE), content_type, "{path}");
            assert_eq!(value(header::CONTENT_LENGTH), length, "{path}");
            let sent = to_bytes(response.into_body(), 1024).await.unwrap();
            assert_eq!(sent, body, "{path}");
        }
    }

    #[tokio::test]
    async fn other_empty_responses_are_unchanged() {
        let _logs = Logs::capture(Level::INFO);

        // 499 and 599 are errors, but have no standard phrase to use as a title.
        for status in [200, 204, 302, 304, 499, 599, 600] {
            let request = request("GET", &format!("/status/{status}"));
            let response = send(router_with_test_routes(), request).await;

            assert_eq!(response.status(), status);
            assert!(
                !response.headers().contains_key(header::CONTENT_TYPE),
                "{status}"
            );
            let body = to_bytes(response.into_body(), 1024).await.unwrap();
            assert!(body.is_empty(), "{status}: {body:?}");
        }
    }

    #[tokio::test]
    async fn a_bare_error_status_keeps_the_headers_of_the_handler() {
        let _logs = Logs::capture(Level::INFO);

        // Any number of zeros is a valid length of zero.
        for length in ["0", "00"] {
            let request = request("GET", &format!("/busy/{length}"));
            let response = send(router_with_test_routes(), request).await;

            assert_eq!(header(&response, "allow"), "GET");
            assert_eq!(header(&response, "retry-after"), "30");
            // Also checks that the length is no longer the handler's.
            error_body(response, 503, "Service Unavailable").await;
        }
    }

    #[tokio::test]
    async fn detail_is_sent_when_a_handler_writes_one() {
        let _logs = Logs::capture(Level::INFO);

        let response = send(router_with_test_routes(), request("GET", "/no-order")).await;

        let body = error_body(response, 404, "Not Found").await;
        assert_eq!(body["detail"], "There is no order 42.");
        assert_eq!(
            field_names(&body),
            ["detail", "request_id", "status", "title"]
        );
    }

    #[tokio::test]
    async fn an_unexpected_error_is_logged_with_its_causes_and_hidden_from_the_client() {
        let logs = Logs::capture(Level::INFO);

        for (path, causes) in [
            (
                "/unexpected",
                "cannot load order: cannot read row: secret-host refused",
            ),
            ("/unexpected-boxed", "secret-text"),
        ] {
            let response = send(router_with_test_routes(), request("GET", path)).await;

            let line = logs.take_one();
            assert_eq!(line["level"], "ERROR");
            assert_eq!(line["message"], "http request");
            assert_eq!(line["http_response_status_code"], 500);
            assert_eq!(line["error"], causes);
            let body = error_body(response, 500, "Internal Server Error").await;
            assert_eq!(field_names(&body), ["request_id", "status", "title"]);
        }
    }

    #[tokio::test]
    async fn a_request_that_takes_too_long_returns_an_error_and_is_logged_once() {
        let logs = Logs::capture(Level::ERROR);
        let unfinished_body = Body::from_stream(stream::pending::<Result<&str, Infallible>>());

        for request in [
            request("GET", "/never"),
            Request::post("/read-body").body(unfinished_body).unwrap(),
        ] {
            let path = request.uri().path().to_owned();
            let sending = send(
                router_with_test_routes_and_limits(SHORT, LARGE, Stopping::default()),
                request,
            );
            // Fails instead of hanging if the request timeout does not work.
            let response = tokio::time::timeout(Duration::from_secs(5), sending)
                .await
                .expect("the request should time out");

            let line = logs.take_one();
            assert_eq!(line["level"], "ERROR");
            assert_eq!(line["message"], "http request");
            assert_eq!(line["http_route"], path);
            assert_eq!(line["http_response_status_code"], 503);
            assert_eq!(line["error"], "the request timed out");
            assert!(duration_ms(&line) >= 50.0, "{line}");
            assert_eq!(line["request_id"], header(&response, "x-request-id"));
            let body = error_body(response, 503, "Service Unavailable").await;
            assert_eq!(field_names(&body), ["request_id", "status", "title"]);
        }
    }

    #[tokio::test]
    async fn a_response_body_can_take_longer_than_the_request_timeout() {
        let _logs = Logs::capture(Level::INFO);
        let router = router_with_test_routes_and_limits(SHORT, LARGE, Stopping::default());

        let response = send(router, request("GET", "/slow-download")).await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(&body[..], b"downloaded");
    }

    const LIMIT: usize = 16;

    fn router_with_limit(request_body_limit: usize) -> Router {
        router_with_test_routes_and_limits(LONG, request_body_limit, Stopping::default())
    }

    /// A body without a declared length, sent in small chunks.
    fn undeclared(length: usize) -> Body {
        let chunks = vec![b'x'; length]
            .chunks(7)
            .map(|chunk| Ok::<_, Infallible>(chunk.to_vec()))
            .collect::<Vec<_>>();
        Body::from_stream(stream::iter(chunks))
    }

    async fn assert_body_too_large(response: Response<Body>, logs: &Logs) {
        let line = logs.take_one();
        assert_eq!(line["level"], "INFO");
        assert_eq!(line["message"], "http request");
        assert_eq!(line["http_response_status_code"], 413);
        assert!(line.get("error").is_none(), "{line}");
        assert_eq!(line["request_id"], header(&response, "x-request-id"));
        let body = error_body(response, 413, "Payload Too Large").await;
        assert_eq!(field_names(&body), ["request_id", "status", "title"]);
    }

    #[tokio::test]
    async fn a_declared_length_over_the_limit_is_rejected_before_the_handler_runs() {
        let logs = Logs::capture(Level::INFO);

        // `/log` would write its own line, and the last path has no handler.
        for (method, path) in [
            ("GET", "/log"),
            ("POST", "/read-body"),
            ("POST", "/unknown"),
        ] {
            let mut request = request(method, path);
            request
                .headers_mut()
                .insert(header::CONTENT_LENGTH, HeaderValue::from(LIMIT + 1));

            let response = send(router_with_limit(LIMIT), request).await;

            assert_body_too_large(response, &logs).await;
        }
    }

    #[tokio::test]
    async fn an_undeclared_length_over_the_limit_is_rejected_when_the_raw_body_is_read() {
        let logs = Logs::capture(Level::INFO);

        for path in ["/read-raw-body", "/read-body-with-context"] {
            let request = Request::post(path).body(undeclared(LIMIT + 1)).unwrap();

            let response = send(router_with_limit(LIMIT), request).await;

            assert_body_too_large(response, &logs).await;
        }
    }

    #[tokio::test]
    async fn an_undeclared_length_over_the_limit_is_rejected_by_an_extractor() {
        let logs = Logs::capture(Level::INFO);
        let request = Request::post("/read-body")
            .body(undeclared(LIMIT + 1))
            .unwrap();

        let response = send(router_with_limit(LIMIT), request).await;

        assert_body_too_large(response, &logs).await;
    }

    #[tokio::test]
    async fn a_limit_above_the_default_of_axum_applies_to_extractors() {
        let _logs = Logs::capture(Level::INFO);
        const THREE_MIB: usize = 3 * 1024 * 1024;
        let request = Request::post("/read-body")
            .body(Body::from("x".repeat(THREE_MIB)))
            .unwrap();

        let response = send(router_with_limit(THREE_MIB), request).await;

        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), THREE_MIB).await.unwrap();
        assert_eq!(body.len(), THREE_MIB);
    }

    #[tokio::test]
    async fn a_body_of_exactly_the_limit_is_accepted() {
        let _logs = Logs::capture(Level::INFO);

        for path in ["/read-body", "/read-raw-body"] {
            let declared = Request::post(path)
                .header(header::CONTENT_LENGTH, LIMIT)
                .body(Body::from("x".repeat(LIMIT)))
                .unwrap();
            let undeclared = Request::post(path).body(undeclared(LIMIT)).unwrap();
            for request in [declared, undeclared] {
                let response = send(router_with_limit(LIMIT), request).await;

                assert_eq!(response.status(), StatusCode::OK, "{path}");
                let body = to_bytes(response.into_body(), 1024).await.unwrap();
                assert_eq!(body, "x".repeat(LIMIT), "{path}");
            }
        }
    }

    #[tokio::test]
    async fn a_handler_that_catches_the_limit_error_chooses_its_response() {
        let _logs = Logs::capture(Level::INFO);

        let same_length = "x".repeat(EXTRACTOR_REJECTION.len());
        for (path, status, text) in [
            ("/own-response/200", 200, "chosen by the handler"),
            ("/own-response/413", 413, "chosen by the handler"),
            ("/own-response-of-same-length", 413, &same_length),
        ] {
            let request = Request::post(path).body(undeclared(LIMIT + 1)).unwrap();

            let response = send(router_with_limit(LIMIT), request).await;

            assert_eq!(response.status(), status, "{path}");
            assert_eq!(
                header(&response, "content-type"),
                "text/plain; charset=utf-8"
            );
            let body = to_bytes(response.into_body(), 1024).await.unwrap();
            assert_eq!(body, text, "{path}");
        }
    }

    /// A streamed body that declares its length, as one from another service does.
    struct Declared {
        body: Body,
        length: usize,
    }

    impl HttpBody for Declared {
        type Data = Bytes;
        type Error = axum::Error;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            context: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, axum::Error>>> {
            Pin::new(&mut self.body).poll_frame(context)
        }

        fn size_hint(&self) -> SizeHint {
            SizeHint::with_exact(self.length as u64)
        }
    }

    #[tokio::test]
    async fn a_response_chosen_after_the_limit_error_can_be_streamed_slowly() {
        let _logs = Logs::capture(Level::INFO);
        // As long as the text of Axum's extractors, which makes the service look at the content.
        let length = EXTRACTOR_REJECTION.len();

        for sent_at_once in [0, 10] {
            let route = post(move |body: Body| async move {
                to_bytes(body, usize::MAX).await.unwrap_err();
                let first = stream::iter((sent_at_once > 0).then(|| "x".repeat(sent_at_once)));
                let rest = stream::once(async move {
                    tokio::time::sleep(SHORT * 3).await;
                    "x".repeat(length - sent_at_once)
                });
                let body = Body::from_stream(first.chain(rest).map(Ok::<_, Infallible>));
                let body = Body::new(Declared { body, length });
                (StatusCode::PAYLOAD_TOO_LARGE, body)
            });
            let router = with_middleware(
                SHORT,
                LIMIT,
                Stopping::default(),
                None,
                Router::new().route("/", route),
            );
            let request = Request::post("/").body(undeclared(LIMIT + 1)).unwrap();

            let response = send(router, request).await;

            assert_eq!(response.status(), 413, "{sent_at_once}");
            assert_eq!(header(&response, "content-length"), length.to_string());
            let body = to_bytes(response.into_body(), 1024).await.unwrap();
            assert_eq!(body, "x".repeat(length), "{sent_at_once}");
        }
    }

    fn broken_body() -> Body {
        Body::from_stream(stream::iter([Err::<&str, _>(Caused("body broke", None))]))
    }

    #[tokio::test]
    async fn other_extractor_rejections_are_unchanged() {
        let _logs = Logs::capture(Level::INFO);

        for (body, text) in [
            (
                Body::from(&b"\xff"[..]),
                "Request body didn't contain valid UTF-8",
            ),
            (broken_body(), "Failed to buffer the request body"),
        ] {
            let request = Request::post("/read-body").body(body).unwrap();

            let response = send(router_with_limit(LIMIT), request).await;

            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{text}");
            assert_eq!(
                header(&response, "content-type"),
                "text/plain; charset=utf-8"
            );
            let body = to_bytes(response.into_body(), 1024).await.unwrap();
            assert!(body.starts_with(text.as_bytes()), "{body:?}");
        }
    }

    #[tokio::test]
    async fn other_errors_from_reading_a_body_are_unexpected() {
        let logs = Logs::capture(Level::INFO);

        for (path, body, cause) in [
            ("/read-raw-body", broken_body(), "body broke"),
            // Within the request body limit, but not within the handler's own.
            (
                "/read-four-bytes",
                undeclared(LIMIT),
                "length limit exceeded",
            ),
        ] {
            let request = Request::post(path).body(body).unwrap();

            let response = send(router_with_limit(LIMIT), request).await;

            let line = logs.take_one();
            assert_eq!(line["level"], "ERROR");
            assert!(line["error"].as_str().unwrap().contains(cause), "{line}");
            error_body(response, 500, "Internal Server Error").await;
        }
    }

    /// A server that runs until it receives signals.
    struct Running {
        address: SocketAddr,
        signals: UnboundedSender<StopSignal>,
        exit_code: oneshot::Receiver<ExitCode>,
    }

    impl Running {
        /// Serves `router` on a real port, with its connections on `workers`. As in the program,
        /// everything else has a thread and a runtime of its own, whose log lines go to `logs`.
        async fn start(
            logs: &Buffer,
            workers: Handle,
            router: impl FnOnce(Stopping) -> Router,
            header_timeout: Duration,
            times: ShutdownTimes,
        ) -> Self {
            let stopping = Stopping::default();
            let router = router(stopping.clone());
            let logs = logs.clone();
            let server = Server::new(workers, router, header_timeout);
            let (signals, mut received) = unbounded_channel();
            let (send_address, address) = oneshot::channel();
            let (send_code, exit_code) = oneshot::channel();
            std::thread::spawn(move || {
                let _logging = tracing::subscriber::set_default(logs.subscriber(Level::INFO));
                let supervisor = Builder::new_current_thread().enable_all().build().unwrap();
                let listener = supervisor
                    .block_on(TcpListener::bind("127.0.0.1:0"))
                    .unwrap();
                send_address.send(listener.local_addr().unwrap()).unwrap();
                let code = supervisor.block_on(serve_until_stopped(
                    server,
                    listener,
                    stopping,
                    times,
                    // Unused, because `logs` gets the lines directly.
                    BackgroundWriter::start(io::sink(), Level::INFO).unwrap(),
                    async |_| {},
                    async || match received.recv().await {
                        Some(signal) => signal,
                        None => std::future::pending().await,
                    },
                ));
                let _ = send_code.send(code);
            });
            Self {
                address: address.await.unwrap(),
                signals,
                exit_code,
            }
        }

        /// Serves the test routes. Every connection is on the test's thread, so its log lines are
        /// captured.
        async fn start_test_routes(
            logs: &Buffer,
            header_timeout: Duration,
            shutdown_timeout: Duration,
        ) -> Self {
            let times = ShutdownTimes {
                delay: Duration::ZERO,
                timeout: shutdown_timeout,
            };
            Self::start_with_times(logs, header_timeout, times).await
        }

        async fn start_with_times(
            logs: &Buffer,
            header_timeout: Duration,
            times: ShutdownTimes,
        ) -> Self {
            let router = |stopping| router_with_test_routes_and_limits(LONG, LARGE, stopping);
            Self::start(logs, Handle::current(), router, header_timeout, times).await
        }

        async fn wait_for_exit(self) -> ExitCode {
            tokio::time::timeout(Duration::from_secs(5), self.exit_code)
                .await
                .expect("the server should stop")
                .unwrap()
        }
    }

    /// Serves the test routes and returns a connection to them.
    async fn connect(header_timeout: Duration) -> TcpStream {
        let running = Running::start_test_routes(&Buffer::default(), header_timeout, LONG).await;
        TcpStream::connect(running.address).await.unwrap()
    }

    /// Reads until the server closes the connection.
    async fn read_until_closed(connection: &mut TcpStream) -> String {
        let mut received = String::new();
        tokio::time::timeout(
            Duration::from_secs(5),
            connection.read_to_string(&mut received),
        )
        .await
        .expect("the server should close the connection")
        .unwrap();
        received
    }

    #[tokio::test]
    async fn a_connection_that_does_not_send_headers_in_time_is_closed() {
        let logs = Logs::capture(Level::DEBUG);

        for sent in ["", "GET / HTTP/1.1\r\nHost: secret"] {
            let mut connection = connect(SHORT).await;
            let started = Instant::now();
            connection.write_all(sent.as_bytes()).await.unwrap();

            assert_eq!(read_until_closed(&mut connection).await, "", "{sent:?}");

            assert!(started.elapsed() >= SHORT / 2, "{sent:?}");
            let line = logs.take_one();
            assert_eq!(line["level"], "DEBUG");
            assert_eq!(line["message"], "connection closed");
            assert_eq!(line["error"], "read header from client timeout");
        }
    }

    #[tokio::test]
    async fn a_malformed_request_is_logged_without_its_content() {
        let logs = Logs::capture(Level::TRACE);

        for sent in [
            // No colon after the header's name.
            "POST /?token=query-marker HTTP/1.1\r\nAuthorization header-marker\r\n\r\nbody-marker",
            "POST /?token=query-marker HTTP/1.1\r\nContent-Length: header-marker\r\n\r\nbody-marker",
            "POST /?token=query-marker HTTP/marker\r\n\r\n",
        ] {
            let mut connection = connect(LONG).await;
            connection.write_all(sent.as_bytes()).await.unwrap();

            let received = read_until_closed(&mut connection).await;

            assert!(received.starts_with("HTTP/1.1 400 "), "{received}");
            let line = logs.take_one();
            assert_eq!(line["message"], "connection closed");
            assert!(!line.to_string().contains("marker"), "{line}");
        }
    }

    #[tokio::test]
    async fn a_connection_can_be_reused_until_it_is_idle_for_too_long() {
        let logs = Logs::capture(Level::INFO);
        let mut connection = connect(SHORT * 4).await;

        for _ in 0..2 {
            connection
                .write_all(b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .await
                .unwrap();
            tokio::time::sleep(SHORT).await;
        }

        let received = read_until_closed(&mut connection).await;
        assert_eq!(received.matches("Hello, world!").count(), 2, "{received}");
        assert_eq!(logs.take().len(), 2);
    }

    #[tokio::test]
    async fn a_handler_can_take_longer_than_the_header_timeout() {
        let _logs = Logs::capture(Level::INFO);
        let mut connection = connect(SHORT).await;

        connection
            .write_all(b"GET /wait HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();

        let received = read_until_closed(&mut connection).await;
        assert!(received.starts_with("HTTP/1.1 200 OK\r\n"), "{received}");
        assert!(received.ends_with("waited"), "{received}");
    }

    /// Opens a connection, sends a request that keeps it open, and waits until the server has it.
    async fn send_on_new_connection(address: SocketAddr, path: &str) -> TcpStream {
        let mut connection = TcpStream::connect(address).await.unwrap();
        connection
            .write_all(format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\n").as_bytes())
            .await
            .unwrap();
        tokio::time::sleep(SHORT).await;
        connection
    }

    #[tokio::test]
    async fn a_graceful_shutdown_finishes_running_requests_and_closes_the_rest_at_once() {
        let logs = Logs::capture(Level::INFO);
        let running = Running::start_test_routes(&logs.buffer, LONG, LONG).await;
        let address = running.address;
        let mut unused = TcpStream::connect(address).await.unwrap();
        let mut idle = send_on_new_connection(address, "/").await;
        let mut waiting = send_on_new_connection(address, "/wait").await;
        let mut downloading = send_on_new_connection(address, "/slow-download").await;

        running.signals.send(Terminate).unwrap();

        assert_eq!(read_until_closed(&mut unused).await, "");
        let greeted = read_until_closed(&mut idle).await;
        assert!(greeted.ends_with("Hello, world!"), "{greeted}");
        assert!(TcpStream::connect(address).await.is_err());
        // The other two requests are still running.
        let lines = logs.take();
        let last = lines.last().unwrap();
        assert_eq!(last["message"], "shutting down", "{lines:?}");
        let waited = read_until_closed(&mut waiting).await;
        let downloaded = read_until_closed(&mut downloading).await;
        let code = running.wait_for_exit().await;

        assert_eq!(code, ExitCode::SUCCESS);
        assert!(waited.ends_with("waited"), "{waited}");
        // The last chunk, so the body is complete.
        assert!(
            downloaded.ends_with("downloaded\r\n0\r\n\r\n"),
            "{downloaded}"
        );
        let lines = logs.take();
        assert_eq!(lines.last().unwrap()["message"], "stopped", "{lines:?}");
    }

    #[tokio::test]
    async fn a_request_that_finishes_just_before_the_shutdown_timeout_is_not_cut_off() {
        let logs = Logs::capture(Level::INFO);
        // `/wait` takes `SHORT * 3`, and has run for `SHORT` when the signal arrives.
        let timeout = SHORT * 2 + Duration::from_millis(35);
        let running = Running::start_test_routes(&logs.buffer, LONG, timeout).await;
        let mut waiting = send_on_new_connection(running.address, "/wait").await;

        running.signals.send(Terminate).unwrap();

        let waited = read_until_closed(&mut waiting).await;
        assert!(waited.ends_with("waited"), "{waited}");
        assert_eq!(running.wait_for_exit().await, ExitCode::SUCCESS);
    }

    #[tokio::test]
    async fn a_request_cut_off_by_a_shutdown_is_logged_once_without_a_status() {
        let logs = Logs::capture(Level::INFO);
        for (timeout, signals, reason) in [
            (SHORT * 2, vec![Terminate], "shutdown timed out"),
            (LONG, vec![Terminate, Interrupt], "shutdown interrupted"),
        ] {
            let running = Running::start_test_routes(&logs.buffer, LONG, timeout).await;
            let mut connections = Vec::new();
            for _ in 0..2 {
                connections.push(send_on_new_connection(running.address, "/never").await);
            }
            assert_eq!(logs.take().len(), 2);

            for signal in signals {
                running.signals.send(signal).unwrap();
            }

            assert_eq!(running.wait_for_exit().await, ExitCode::FAILURE);
            let lines = logs.take();
            assert_eq!(lines.len(), 4, "{lines:?}");
            assert_eq!(lines[0]["message"], "shutting down");
            assert_eq!(lines[1]["message"], reason);
            assert_eq!(lines[1]["connections"], 2);
            for line in &lines[2..] {
                assert_eq!(line["level"], "WARN");
                assert_eq!(line["message"], "http request");
                assert_eq!(line["http_route"], "/never");
                assert!(line.get("http_response_status_code").is_none(), "{line}");
            }
        }
    }

    #[tokio::test]
    async fn requests_are_served_during_the_shutdown_delay_and_then_close_their_connections() {
        let logs = Logs::capture(Level::INFO);
        let times = ShutdownTimes {
            delay: SHORT * 8,
            timeout: LONG,
        };
        let running = Running::start_with_times(&logs.buffer, LONG, times).await;
        let address = running.address;
        let mut idle = send_on_new_connection(address, "/").await;
        let mut waiting = send_on_new_connection(address, "/wait").await;

        let stopping = Instant::now();
        running.signals.send(Terminate).unwrap();
        tokio::time::sleep(SHORT).await;

        // None of these requests asks for its connection to be closed.
        let mut new = send_on_new_connection(address, "/").await;
        let mut ready = send_on_new_connection(address, "/readyz").await;
        idle.write_all(b"GET /livez HTTP/1.1\r\nHost: localhost\r\n\r\n")
            .await
            .unwrap();
        let new = read_until_closed(&mut new).await;
        let ready = read_until_closed(&mut ready).await;
        let reused = read_until_closed(&mut idle).await;
        let waited = read_until_closed(&mut waiting).await;
        assert!(stopping.elapsed() < times.delay, "the delay is over");

        assert!(new.starts_with("HTTP/1.1 200 OK\r\n"), "{new}");
        assert!(new.contains("\r\nconnection: close\r\n"), "{new}");
        assert!(new.ends_with("Hello, world!"), "{new}");
        assert!(ready.starts_with("HTTP/1.1 503 "), "{ready}");
        assert!(ready.contains("\r\nconnection: close\r\n"), "{ready}");
        // The first response is from before the signal.
        let (before, after) = reused.split_once("Hello, world!").unwrap();
        assert!(!before.contains("connection:"), "{before}");
        assert!(after.starts_with("HTTP/1.1 200 OK\r\n"), "{after}");
        assert!(after.contains("\r\nconnection: close\r\n"), "{after}");
        // This request started before the signal.
        assert!(waited.contains("\r\nconnection: close\r\n"), "{waited}");
        assert!(waited.ends_with("waited"), "{waited}");

        assert_eq!(running.wait_for_exit().await, ExitCode::SUCCESS);
        assert!(stopping.elapsed() >= times.delay);
        assert!(TcpStream::connect(address).await.is_err());
        let lines = logs.take();
        assert_eq!(lines.last().unwrap()["message"], "stopped", "{lines:?}");
    }

    /// By default Hyper adds `keep-alive` to a response for such a client.
    #[tokio::test]
    async fn an_http_1_0_client_is_not_told_to_keep_its_connection_during_the_shutdown_delay() {
        let logs = Logs::capture(Level::INFO);
        let times = ShutdownTimes {
            delay: LONG,
            timeout: LONG,
        };
        let running = Running::start_with_times(&logs.buffer, LONG, times).await;
        running.signals.send(Terminate).unwrap();
        tokio::time::sleep(SHORT).await;

        let mut connection = TcpStream::connect(running.address).await.unwrap();
        connection
            .write_all(b"GET / HTTP/1.0\r\nConnection: keep-alive\r\n\r\n")
            .await
            .unwrap();

        let received = read_until_closed(&mut connection).await;
        assert!(received.starts_with("HTTP/1.0 200 OK\r\n"), "{received}");
        assert!(received.contains("\r\nconnection: close\r\n"), "{received}");
    }

    #[tokio::test]
    async fn the_shutdown_timeout_starts_when_the_shutdown_delay_ends() {
        let logs = Logs::capture(Level::INFO);
        let times = ShutdownTimes {
            delay: SHORT * 3,
            timeout: SHORT * 3,
        };
        let running = Running::start_with_times(&logs.buffer, LONG, times).await;
        let address = running.address;
        let mut idle = send_on_new_connection(address, "/").await;
        let _never = send_on_new_connection(address, "/never").await;

        let stopping = Instant::now();
        running.signals.send(Terminate).unwrap();

        // Idle connections stay open until the delay ends.
        read_until_closed(&mut idle).await;
        assert!(stopping.elapsed() >= times.delay);
        assert!(TcpStream::connect(address).await.is_err());
        assert_eq!(running.wait_for_exit().await, ExitCode::FAILURE);
        let elapsed = stopping.elapsed();
        assert!(elapsed >= times.delay + times.timeout, "{elapsed:?}");
        let lines = logs.take();
        let timed_out = &lines[lines.len() - 2];
        assert_eq!(timed_out["message"], "shutdown timed out", "{lines:?}");
        assert_eq!(timed_out["connections"], 1);
    }

    #[tokio::test]
    async fn a_second_signal_during_the_shutdown_delay_stops_the_service_immediately() {
        let logs = Logs::capture(Level::INFO);
        let times = ShutdownTimes {
            delay: LONG,
            timeout: LONG,
        };
        let running = Running::start_with_times(&logs.buffer, LONG, times).await;
        let _never = send_on_new_connection(running.address, "/never").await;
        logs.take();
        running.signals.send(Terminate).unwrap();
        tokio::time::sleep(SHORT).await;
        assert_eq!(logs.take_one()["message"], "shutting down");
        // The port is still open.
        drop(send_on_new_connection(running.address, "/").await);
        assert_eq!(logs.take_one()["http_route"], "/");

        let stopping = Instant::now();
        running.signals.send(Interrupt).unwrap();

        assert_eq!(running.wait_for_exit().await, ExitCode::FAILURE);
        assert!(stopping.elapsed() < TOLERANCE, "{:?}", stopping.elapsed());
        let lines = logs.take();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0]["level"], "WARN");
        assert_eq!(lines[0]["message"], "shutdown interrupted");
        assert_eq!(lines[0]["signal"], "SIGINT");
        assert_eq!(lines[0]["connections"], 1);
        assert_eq!(lines[1]["http_route"], "/never");
        assert!(
            lines[1].get("http_response_status_code").is_none(),
            "{lines:?}"
        );
    }

    /// How late an exit can be, with time for scheduling. Less than any wait worth finding.
    const TOLERANCE: Duration = Duration::from_millis(40);

    /// A runtime with one worker thread, whose log lines go to `logs`.
    fn one_worker(logs: &Buffer) -> Runtime {
        let logs = logs.clone();
        Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .on_thread_start(move || {
                let subscriber = logs.subscriber(Level::INFO);
                // Applies until the thread ends.
                std::mem::forget(tracing::subscriber::set_default(subscriber));
            })
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn requests_that_are_slow_to_cancel_do_not_add_up_to_a_late_exit() {
        struct SlowToDrop;
        impl Drop for SlowToDrop {
            fn drop(&mut self) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        let logs = Logs::capture(Level::INFO);

        for (timeout, second_signal) in [(SHORT * 2, false), (LONG, true)] {
            let workers = one_worker(&logs.buffer);
            let (started, mut has_started) = unbounded_channel();
            let wait = move || async move {
                let _slow = SlowToDrop;
                started.send(()).unwrap();
                std::future::pending::<()>().await
            };
            let routes = Router::new().route("/never", get(wait));
            let router = |stopping| with_middleware(LONG, LARGE, stopping, None, routes);
            let running = Running::start(
                &logs.buffer,
                workers.handle().clone(),
                router,
                LONG,
                ShutdownTimes {
                    delay: Duration::ZERO,
                    timeout,
                },
            )
            .await;
            let mut clients = Vec::new();
            for _ in 0..40 {
                let mut client = TcpStream::connect(running.address).await.unwrap();
                client
                    .write_all(b"GET /never HTTP/1.1\r\nHost: localhost\r\n\r\n")
                    .await
                    .unwrap();
                has_started.recv().await.unwrap();
                clients.push(client);
            }

            let mut stopping = Instant::now();
            running.signals.send(Terminate).unwrap();
            let mut limit = timeout;
            if second_signal {
                tokio::time::sleep(SHORT).await;
                stopping = Instant::now();
                limit = Duration::ZERO;
                running.signals.send(Interrupt).unwrap();
            }
            let code = running.wait_for_exit().await;
            let elapsed = stopping.elapsed();
            workers.shutdown_background();

            assert_eq!(code, ExitCode::FAILURE);
            assert!(elapsed >= limit, "{elapsed:?} for {limit:?}");
            assert!(elapsed < limit + TOLERANCE, "{elapsed:?} for {limit:?}");
        }
    }

    /// Its connections run on one worker thread, which blocking code occupies.
    #[tokio::test]
    async fn blocking_code_on_every_worker_does_not_delay_a_shutdown() {
        let logs = Logs::capture(Level::INFO);

        for (timeout, second_signal) in [(SHORT * 6, false), (LONG, true)] {
            let workers = one_worker(&logs.buffer);
            let (started, mut has_started) = unbounded_channel();
            let block = move || async move {
                started.send(()).unwrap();
                std::thread::sleep(LONG);
            };
            let routes = Router::new().route("/block", get(block));
            let router = |stopping| with_middleware(LONG, LARGE, stopping, None, routes);
            let running = Running::start(
                &logs.buffer,
                workers.handle().clone(),
                router,
                LONG,
                ShutdownTimes {
                    delay: Duration::ZERO,
                    timeout,
                },
            )
            .await;
            let address = running.address;
            let _client = send_on_new_connection(address, "/block").await;
            has_started.recv().await.unwrap();

            let mut stopping = Instant::now();
            running.signals.send(Terminate).unwrap();
            tokio::time::sleep(SHORT).await;
            assert!(TcpStream::connect(address).await.is_err());
            assert!(running.exit_code.is_empty());
            let mut limit = timeout;
            if second_signal {
                stopping = Instant::now();
                limit = Duration::ZERO;
                running.signals.send(Interrupt).unwrap();
            }
            let code = running.wait_for_exit().await;
            let elapsed = stopping.elapsed();
            workers.shutdown_background();

            assert_eq!(code, ExitCode::FAILURE);
            assert!(elapsed < limit + TOLERANCE, "{elapsed:?} for {limit:?}");
            let lines = logs.take();
            assert_eq!(lines.len(), 2, "{lines:?}");
            assert_eq!(lines[1]["connections"], 1);
        }
    }

    #[tokio::test]
    async fn only_unexpected_errors_add_an_error_field() {
        let logs = Logs::capture(Level::INFO);

        for (method, path) in [("GET", "/"), ("GET", "/unknown"), ("POST", "/")] {
            send(router(), request(method, path)).await;

            let line = logs.take_one();
            assert!(line.get("error").is_none(), "{line}");
        }
    }

    #[tokio::test]
    async fn a_panic_in_a_handler_returns_an_error_and_is_logged_with_both_ids() {
        let logs = Logs::capture(Level::ERROR);
        let router = router_with_test_routes();

        let response = {
            let _reporting = PanicReporting::start();
            send(router.clone(), request("GET", "/panic")).await
        };

        let lines = logs.take();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0]["message"], "panic");
        assert_eq!(lines[0]["error"], "secret-order 42 is broken");
        assert_location(&lines[0]);
        assert_eq!(lines[1]["message"], "http request");
        assert_eq!(lines[1]["http_route"], "/panic");
        assert_eq!(lines[1]["http_response_status_code"], 500);
        assert_eq!(lines[1]["error"], "the handler panicked");
        for line in &lines {
            assert_eq!(line["level"], "ERROR");
            assert_eq!(line["request_id"], header(&response, "x-request-id"));
            assert_eq!(
                line["correlation_id"],
                header(&response, "x-correlation-id")
            );
        }
        let body = error_body(response, 500, "Internal Server Error").await;
        assert_eq!(field_names(&body), ["request_id", "status", "title"]);

        let response = send(router, request("GET", "/")).await;
        assert_eq!(response.status(), StatusCode::OK);
    }

    /// Only `routes`, behind the real middleware.
    fn router_with(routes: Router) -> Router {
        with_middleware(LONG, LARGE, Stopping::default(), None, routes)
    }

    /// Routes that call an upstream, behind the real middleware. `/any` returns its response
    /// whatever the status, and `/success` only if the status is a success. Both use GET, and
    /// `/connect` uses CONNECT.
    fn router_calling(client: Client, url: &str) -> Router {
        let url = url.to_owned();
        let (connecting, connect_url) = (client.clone(), url.clone());
        let call = async move |any: bool| {
            let response = client.get(&url).send().await?;
            let response = if any {
                response
            } else {
                response.require_success()?
            };
            Ok::<_, Error>((response.status, response.headers, response.body))
        };
        let any = call.clone();
        let connect = async move || {
            let request = connecting.request(Method::CONNECT, &connect_url);
            Ok::<_, Error>(request.send().await?.status)
        };
        router_with(
            Router::new()
                .route("/connect", get(connect))
                .route("/any", get(async move || any(true).await))
                .route("/success", get(async move || call(false).await)),
        )
    }

    /// An upstream that answers every request with `response`.
    async fn upstream(response: ResponseTemplate) -> MockServer {
        let upstream = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(response)
            .mount(&upstream)
            .await;
        upstream
    }

    #[tokio::test]
    async fn a_handler_gets_the_response_of_an_upstream_whatever_its_status() {
        let _logs = Logs::capture(Level::INFO);

        for status in [200, 302, 404, 500] {
            let response = ResponseTemplate::new(status)
                .insert_header("x-stock", "7")
                .insert_header("location", "/elsewhere")
                .set_body_string("in stock");
            let upstream = upstream(response).await;
            let router = router_calling(Client::new(Limits::default(), None), &upstream.uri());

            let response = send(router, request("GET", "/any")).await;

            assert_eq!(response.status(), status);
            assert_eq!(header(&response, "x-stock"), "7");
            let body = to_bytes(response.into_body(), 1024).await.unwrap();
            assert_eq!(body, "in stock");
            // One attempt, and no redirect was followed.
            let received = upstream.received_requests().await.unwrap();
            assert_eq!(received.len(), 1, "{status}");
        }
    }

    /// An upstream that answers the first request with `first`, and every later one with `then`.
    async fn upstream_in_turn(first: ResponseTemplate, then: ResponseTemplate) -> MockServer {
        let upstream = upstream(then).await;
        Mock::given(wiremock::matchers::any())
            .respond_with(first)
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&upstream)
            .await;
        upstream
    }

    #[tokio::test]
    async fn a_call_that_fails_once_is_tried_again() {
        let _logs = Logs::capture(Level::INFO);
        let ok = ResponseTemplate::new(200).set_body_string("in stock");
        let upstream = upstream_in_turn(ResponseTemplate::new(503), ok).await;

        let router = router_calling(Client::new(Limits::default(), None), &upstream.uri());
        let response = send(router, request("GET", "/any")).await;

        assert_eq!(response.status(), 200);
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(body, "in stock");
        assert_eq!(upstream.received_requests().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn only_some_statuses_are_tried_again_and_the_last_response_is_returned() {
        let _logs = Logs::capture(Level::INFO);

        for (status, attempts) in [
            (429, 3),
            (502, 3),
            (503, 3),
            (504, 3),
            (408, 1),
            (500, 1),
            (501, 1),
            (505, 1),
        ] {
            let response = ResponseTemplate::new(status).set_body_string("try later");
            let upstream = upstream(response).await;
            let router = router_calling(Client::new(Limits::default(), None), &upstream.uri());

            let response = send(router, request("GET", "/any")).await;

            assert_eq!(response.status(), status);
            let body = to_bytes(response.into_body(), 1024).await.unwrap();
            assert_eq!(body, "try later");
            let received = upstream.received_requests().await.unwrap();
            assert_eq!(received.len(), attempts, "{status}");
        }
    }

    #[tokio::test]
    async fn a_client_can_change_the_number_of_attempts() {
        let _logs = Logs::capture(Level::INFO);

        for (limit, attempts) in [(0, 1), (1, 1), (2, 2), (5, 5)] {
            let upstream = upstream(ResponseTemplate::new(503)).await;
            let limits = Limits {
                attempts: limit,
                ..Limits::default()
            };
            let router = router_calling(Client::new(limits, None), &upstream.uri());

            send(router, request("GET", "/any")).await;

            let received = upstream.received_requests().await.unwrap();
            assert_eq!(received.len(), attempts, "{limit}");
        }
    }

    /// Calls `url` with `method` from a handler, with the body `two books`, and returns how often
    /// the upstream received it.
    async fn attempts_of(method: Method, safe_to_repeat: bool) -> usize {
        let upstream = upstream(ResponseTemplate::new(503)).await;
        let url = upstream.uri();
        let client = Client::new(Limits::default(), None);
        let calling = method.clone();
        let router = router_with(Router::new().route(
            "/call",
            get(async move || {
                let mut request = client.request(calling, &url).body("two books");
                if safe_to_repeat {
                    request = request.safe_to_repeat();
                }
                Ok::<_, Error>(request.send().await?.status)
            }),
        ));

        send(router, request("GET", "/call")).await;

        let received = upstream.received_requests().await.unwrap();
        for attempt in &received {
            assert_eq!(attempt.method, method);
            assert_eq!(attempt.body, b"two books");
        }
        received.len()
    }

    #[tokio::test]
    async fn only_a_request_that_is_safe_to_repeat_is_tried_again() {
        let _logs = Logs::capture(Level::INFO);

        for method in [
            Method::GET,
            Method::HEAD,
            Method::OPTIONS,
            Method::PUT,
            Method::DELETE,
        ] {
            assert_eq!(attempts_of(method.clone(), false).await, 3, "{method}");
        }
        let other = Method::from_bytes(b"PURGE").unwrap();
        for method in [Method::POST, Method::PATCH, Method::TRACE, other] {
            assert_eq!(attempts_of(method.clone(), false).await, 1, "{method}");
            assert_eq!(attempts_of(method.clone(), true).await, 3, "{method}");
        }
    }

    /// Calls an upstream that first answers 503 with `retry_after`, and then 200. Returns the
    /// status that the handler got, the number of attempts and how long the call took.
    async fn call_told_to_retry_after(retry_after: &str) -> (StatusCode, usize, Duration) {
        let unavailable = ResponseTemplate::new(503).insert_header("retry-after", retry_after);
        let upstream = upstream_in_turn(unavailable, ResponseTemplate::new(200)).await;
        let router = router_calling(Client::new(Limits::default(), None), &upstream.uri());

        let start = Instant::now();
        let response = send(router, request("GET", "/any")).await;

        let took = start.elapsed();
        let attempts = upstream.received_requests().await.unwrap().len();
        (response.status(), attempts, took)
    }

    #[tokio::test]
    async fn a_retry_waits_at_least_as_long_as_retry_after_says() {
        let _logs = Logs::capture(Level::INFO);

        let (status, attempts, took) = call_told_to_retry_after("1").await;

        assert_eq!((status, attempts), (StatusCode::OK, 2));
        assert!(took >= Duration::from_secs(1), "{took:?}");

        // A date has no fraction of a second, so this one is between 1 and 2 seconds away.
        let date = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(2));

        let (status, attempts, _) = call_told_to_retry_after(&date).await;

        assert_eq!((status, attempts), (StatusCode::OK, 2), "{date}");
        let early = httpdate::parse_http_date(&date)
            .unwrap()
            .duration_since(SystemTime::now());
        assert!(early.is_err(), "{early:?} before {date}");
    }

    #[tokio::test]
    async fn retry_after_counts_although_the_body_that_follows_it_is_lost() {
        let _logs = Logs::capture(Level::INFO);
        let cut_off =
            "HTTP/1.1 503 Service Unavailable\r\nretry-after: 1\r\ncontent-length: 20\r\n\r\nhalf";

        for then in [Then::Close, Then::Stall] {
            let answers = vec![(cut_off.to_owned(), then), (OK.to_owned(), Then::Close)];
            let (upstream, _) = raw_upstream_in_turn(answers).await;
            let limits = Limits {
                attempt_timeout: Duration::from_millis(500),
                ..UNREACHED_LIMITS
            };
            let router = router_calling(Client::new(limits, None), &format!("http://{upstream}/"));

            let start = Instant::now();
            let response = send(router, request("GET", "/any")).await;

            assert_eq!(response.status(), 200, "{then:?}");
            // A stalled body has used up the attempt timeout before the wait starts.
            let least = match then {
                Then::Stall => Duration::from_millis(1500),
                _ => Duration::from_secs(1),
            };
            let took = start.elapsed();
            assert!(took >= least, "{then:?}: {took:?}");
        }
    }

    #[tokio::test]
    async fn a_retry_after_date_is_not_counted_again_after_a_slow_body() {
        let _logs = Logs::capture(Level::INFO);
        let limits = Limits {
            attempt_timeout: Duration::from_secs(2),
            call_timeout: Duration::from_secs(3),
            ..UNREACHED_LIMITS
        };
        // Between 1 and 2 seconds away, so it has passed when the attempt times out, and waiting
        // as long again would outlast the call.
        let date = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(2));
        let stalled = format!(
            "HTTP/1.1 503 Service Unavailable\r\nretry-after: {date}\r\ncontent-length: 20\r\n\r\n"
        );
        let answers = vec![(stalled, Then::Stall), (OK.to_owned(), Then::Close)];
        let (upstream, _) = raw_upstream_in_turn(answers).await;
        let router = router_calling(Client::new(limits, None), &format!("http://{upstream}/"));

        let response = send(router, request("GET", "/any")).await;

        assert_eq!(response.status(), 200);
    }

    /// Nothing says which of two values the upstream means.
    #[tokio::test]
    async fn a_repeated_retry_after_is_ignored() {
        let _logs = Logs::capture(Level::INFO);
        let repeated = "HTTP/1.1 503 Service Unavailable\r\nretry-after: 3600\r\nretry-after: 1\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
        let answers = vec![
            (repeated.to_owned(), Then::Close),
            (OK.to_owned(), Then::Close),
        ];
        let (upstream, _) = raw_upstream_in_turn(answers).await;
        let client = Client::new(UNREACHED_LIMITS, None);
        let router = router_calling(client, &format!("http://{upstream}/"));

        let start = Instant::now();
        let response = send(router, request("GET", "/any")).await;

        assert_eq!(response.status(), 200);
        let took = start.elapsed();
        assert!(took < Duration::from_secs(1), "{took:?}");
    }

    /// A busy service can wake up long after a wait should have ended.
    #[tokio::test]
    async fn a_wait_that_ends_after_the_call_timeout_returns_the_last_response() {
        let logs = Logs::capture(Level::INFO);
        let unavailable = ResponseTemplate::new(503).insert_header("retry-after", "1");
        let upstream = upstream(unavailable).await;
        let limits = Limits {
            call_timeout: Duration::from_millis(1500),
            ..UNREACHED_LIMITS
        };
        let router = router_calling(Client::new(limits, None), &upstream.uri());
        // Holds up the only thread of the test in the middle of the wait, until after the call
        // timeout.
        tokio::spawn(async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            std::thread::sleep(Duration::from_millis(1500));
        });

        let response = send(router, request("GET", "/any")).await;

        assert_eq!(response.status(), 503);
        assert_eq!(upstream.received_requests().await.unwrap().len(), 1);
        // No retry was made, so there is nothing to warn about.
        let lines = logs.take();
        assert!(
            lines.iter().all(|line| line["level"] != "WARN"),
            "{lines:?}"
        );
    }

    #[tokio::test]
    async fn an_invalid_or_past_retry_after_does_not_delay_a_retry() {
        let _logs = Logs::capture(Level::INFO);

        for retry_after in [
            "",
            "soon",
            "-5",
            "+5",
            "5.0",
            "5s",
            "Fri, 32 Dec 2100 00:00:00 GMT",
            "Sun, 06 Nov 1994 08:49:37 GMT",
        ] {
            let (status, attempts, took) = call_told_to_retry_after(retry_after).await;

            assert_eq!((status, attempts), (StatusCode::OK, 2), "{retry_after}");
            assert!(took < Duration::from_secs(1), "{retry_after}: {took:?}");
        }
    }

    #[tokio::test]
    async fn a_wait_that_would_outlast_the_call_timeout_returns_the_response_at_once() {
        let _logs = Logs::capture(Level::INFO);

        for retry_after in ["7", "99999999999999999999", "Fri, 31 Dec 2100 00:00:00 GMT"] {
            let (status, attempts, took) = call_told_to_retry_after(retry_after).await;

            let expected = (StatusCode::SERVICE_UNAVAILABLE, 1);
            assert_eq!((status, attempts), expected, "{retry_after}");
            assert!(took < Duration::from_secs(1), "{retry_after}: {took:?}");
        }
    }

    #[tokio::test]
    async fn the_call_timeout_cuts_the_last_attempt_short() {
        let answers = vec![
            (UNAVAILABLE.to_owned(), Then::Close),
            (String::new(), Then::Stall),
        ];
        let (upstream, connections) = raw_upstream_in_turn(answers).await;
        let limits = Limits {
            call_timeout: Duration::from_secs(1),
            ..UNREACHED_LIMITS
        };

        let start = Instant::now();
        let cause = format!("call to {upstream} failed: the call timed out");
        assert_times_out(limits, &format!("http://{upstream}/"), &cause).await;

        assert_eq!(connections.load(Ordering::SeqCst), 2);
        let took = start.elapsed();
        assert!(took < Duration::from_secs(3), "{took:?}");
    }

    /// The values of `name` in each request that `upstream` received, in order.
    async fn received(upstream: &MockServer, name: &str) -> Vec<Vec<String>> {
        let received = upstream.received_requests().await.unwrap();
        received
            .iter()
            .map(|request| {
                let values = request.headers.get_all(name).iter();
                values
                    .map(|value| value.to_str().unwrap().to_owned())
                    .collect()
            })
            .collect()
    }

    #[tokio::test]
    async fn every_attempt_sends_the_correlation_id_of_its_request_and_not_the_request_id() {
        let _logs = Logs::capture(Level::INFO);
        let upstream = upstream(ResponseTemplate::new(503)).await;
        let router = router_calling(Client::new(Limits::default(), None), &upstream.uri());

        let request = traced_request("/any", &[("x-correlation-id", "checkout-42")]);
        send(router, request).await;

        let sent = received(&upstream, "x-correlation-id").await;
        assert_eq!(sent, vec![vec!["checkout-42"]; 3]);
        let request_ids = received(&upstream, "x-request-id").await;
        assert_eq!(request_ids, vec![Vec::<String>::new(); 3]);
    }

    /// The client spans among `spans`, in the order in which they ended.
    fn client_spans(spans: &[SpanData]) -> Vec<&SpanData> {
        spans
            .iter()
            .filter(|span| span.span_kind == SpanKind::Client)
            .collect()
    }

    #[tokio::test]
    async fn every_attempt_has_a_client_span_below_the_span_of_its_request() {
        let (_logs, spans) = Logs::capture_with_spans(Level::INFO);
        let ok = ResponseTemplate::new(200).set_body_string("secret");
        let upstream = upstream_in_turn(ResponseTemplate::new(503), ok).await;
        let address = *upstream.address();
        let url =
            format!("http://secret-user:secret-pass@{address}/secret-path/42?key=secret#secret");
        let router = router_calling(Client::new(Limits::default(), None), &url);

        send(router, request("GET", "/any")).await;

        let spans = spans.take();
        let server = spans.last().unwrap();
        assert_eq!(server.span_kind, SpanKind::Server);
        let [first, retry] = client_spans(&spans)[..] else {
            panic!("{spans:?}");
        };
        for span in [first, retry] {
            assert_eq!(span.name, "GET");
            assert_eq!(span.parent_span_id, server.span_context.span_id());
            assert!(!format!("{span:?}").contains("secret"), "{span:?}");
        }
        // Only the scheme, host and port.
        let url = format!("http://{address}");
        let port = address.port().to_string();
        let shared = [
            ("http.request.method", "GET"),
            ("network.protocol.version", "1.1"),
            ("server.address", "127.0.0.1"),
            ("server.port", &port),
            ("url.full", &url),
        ];
        let mut failed = shared.to_vec();
        failed.extend([("error.type", "503"), ("http.response.status_code", "503")]);
        failed.sort_unstable();
        assert_eq!(attributes(first), labels(&failed));
        assert_eq!(first.status, Status::error(""));
        let mut succeeded = shared.to_vec();
        succeeded.extend([
            ("http.request.resend_count", "1"),
            ("http.response.status_code", "200"),
        ]);
        succeeded.sort_unstable();
        assert_eq!(attributes(retry), labels(&succeeded));
        assert_eq!(retry.status, Status::Unset);
    }

    #[tokio::test]
    async fn every_attempt_sends_a_traceparent_that_names_its_own_span() {
        for (flags, exported) in [("01", 3), ("00", 0)] {
            let (_logs, spans) = Logs::capture_with_spans(Level::INFO);
            let upstream = upstream(ResponseTemplate::new(503)).await;
            let router = router_calling(Client::new(Limits::default(), None), &upstream.uri());
            let parent = format!("00-{TRACE_ID}-{PARENT_ID}-{flags}");
            let headers = [("traceparent", &*parent), ("tracestate", "vendor=a")];

            send(router, traced_request("/any", &headers)).await;

            let spans = spans.take();
            let attempts = client_spans(&spans);
            assert_eq!(attempts.len(), exported, "{flags}");
            let sent = received(&upstream, "traceparent").await;
            let span_ids: HashSet<_> = sent
                .iter()
                .map(|values| {
                    let [traceparent] = &values[..] else {
                        panic!("{values:?}");
                    };
                    let parts: Vec<_> = traceparent.split('-').collect();
                    assert_eq!(parts[..2], ["00", TRACE_ID], "{traceparent}");
                    assert_eq!(parts[3], flags, "{traceparent}");
                    assert_ne!(parts[2], PARENT_ID);
                    parts[2].to_owned()
                })
                .collect();
            assert_eq!(span_ids.len(), 3, "{sent:?}");
            for (values, span) in sent.iter().zip(attempts) {
                let id = span.span_context.span_id().to_string();
                assert!(values[0].contains(&id), "{values:?} {id}");
            }
            let states = received(&upstream, "tracestate").await;
            assert_eq!(states, vec![vec!["vendor=a"]; 3]);
        }
    }

    #[tokio::test]
    async fn without_telemetry_an_attempt_sends_no_trace_context() {
        let _logs = Logs::capture(Level::INFO);
        let upstream = upstream(ResponseTemplate::new(200)).await;
        let router = router_calling(Client::new(Limits::default(), None), &upstream.uri());
        let parent = format!("00-{TRACE_ID}-{PARENT_ID}-01");
        let headers = [
            ("traceparent", &*parent),
            ("tracestate", "vendor=a"),
            ("x-correlation-id", "checkout-42"),
        ];

        send(router, traced_request("/any", &headers)).await;

        for name in ["traceparent", "tracestate"] {
            assert_eq!(received(&upstream, name).await, [Vec::<String>::new()]);
        }
        let sent = received(&upstream, "x-correlation-id").await;
        assert_eq!(sent, [["checkout-42"]]);
    }

    /// Calls the upstream from `/call`, as `call` says, behind the real middleware.
    fn router_sending(upstream: &MockServer, call: impl Fn(&str) -> OutgoingRequest) -> Router {
        let url = upstream.uri();
        let request = Arc::new(Mutex::new(Some(call(&url))));
        let calling = get(async move || {
            let request = request.lock().unwrap().take().expect("one call");
            Ok::<_, Error>(request.send().await?.status)
        });
        router_with(Router::new().route("/call", calling))
    }

    #[tokio::test]
    async fn the_headers_of_a_request_replace_those_that_a_handler_sets() {
        let (_logs, _spans) = Logs::capture_with_spans(Level::INFO);
        let upstream = upstream(ResponseTemplate::new(200)).await;
        let router = router_sending(&upstream, |url| {
            let own = HeaderValue::from_static("own");
            Client::new(Limits::default(), None)
                .get(url)
                .header(HeaderName::from_static("x-correlation-id"), own.clone())
                .header(HeaderName::from_static("traceparent"), own.clone())
                .header(HeaderName::from_static("tracestate"), own)
        });

        send(
            router,
            traced_request("/call", &[("x-correlation-id", "a")]),
        )
        .await;

        assert_eq!(received(&upstream, "x-correlation-id").await, [["a"]]);
        let traceparent = received(&upstream, "traceparent").await;
        assert_eq!(traceparent[0].len(), 1, "{traceparent:?}");
        assert_ne!(traceparent[0][0], "own");
        let tracestate = received(&upstream, "tracestate").await;
        assert_eq!(tracestate, [Vec::<String>::new()]);
    }

    /// Calls `url` once from a handler, and returns the `error.type` and status of the span of
    /// that attempt. It must be marked as an error, and measured with the same two.
    async fn failed_attempt(limits: Limits, url: &str) -> (String, Option<String>) {
        let (_logs, spans) = Logs::capture_with_spans(Level::INFO);
        let limits = Limits {
            attempts: 1,
            ..limits
        };
        let measured = Measured::start();
        let router = router_calling(measured.client(limits), url);
        // Fails instead of hanging if a limit does not work.
        let sending = send(router, request("GET", "/any"));
        tokio::time::timeout(Duration::from_secs(5), sending)
            .await
            .expect("the call should end");

        let spans = spans.take();
        let [attempt] = client_spans(&spans)[..] else {
            panic!("{spans:?}");
        };
        assert_eq!(attempt.status, Status::error(""));
        assert!(!format!("{attempt:?}").contains("secret"), "{attempt:?}");
        let error = attribute(attempt, "error.type").expect("an error type");
        let status = attribute(attempt, "http.response.status_code");
        let series = measured.only_attempts();
        assert_eq!(series.requests, 1);
        assert_eq!(series.label("error.type"), Some(&*error), "{url}");
        let measured_status = series.label("http.response.status_code");
        assert_eq!(measured_status, status.as_deref(), "{url}");
        assert!(!format!("{series:?}").contains("secret"), "{series:?}");
        (error, status)
    }

    #[tokio::test]
    async fn a_failed_or_timed_out_attempt_is_an_error_in_its_span_and_metric() {
        let attempt_limit = Limits {
            attempt_timeout: SHORT,
            ..UNREACHED_LIMITS
        };
        let call_limit = Limits {
            call_timeout: SHORT,
            ..UNREACHED_LIMITS
        };
        let connection_limit = Limits {
            connection_timeout: SHORT,
            ..UNREACHED_LIMITS
        };
        let body_limit = Limits {
            response_body: 10,
            ..UNREACHED_LIMITS
        };
        let silent = raw_upstream("", Then::Stall).await;
        let half = "HTTP/1.1 200 OK\r\ncontent-length: 20\r\n\r\nsecret";
        let large = "HTTP/1.1 200 OK\r\ncontent-length: 11\r\n\r\n";
        let not_found = "HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n";
        // Not a status that HTTP defines. RFC 9110 has it treated like a 5xx.
        let invalid = "HTTP/1.1 600 Unknown\r\ncontent-length: 0\r\n\r\n";

        for (limits, scheme, address, error, status) in [
            (
                UNREACHED_LIMITS,
                "http",
                refusing_address().await,
                "connection_error",
                None,
            ),
            (attempt_limit, "http", silent, "timeout", None),
            (call_limit, "http", silent, "timeout", None),
            // The upstream never answers the TLS handshake.
            (connection_limit, "https", silent, "timeout", None),
            (
                attempt_limit,
                "http",
                raw_upstream(half, Then::Stall).await,
                "timeout",
                Some("200"),
            ),
            (
                UNREACHED_LIMITS,
                "http",
                raw_upstream(half, Then::Close).await,
                "connection_error",
                Some("200"),
            ),
            (
                body_limit,
                "http",
                raw_upstream(large, Then::Stall).await,
                "response_body_too_large",
                Some("200"),
            ),
            (
                UNREACHED_LIMITS,
                "http",
                raw_upstream("secret\r\n\r\n", Then::Close).await,
                "_OTHER",
                None,
            ),
            (
                UNREACHED_LIMITS,
                "http",
                raw_upstream(not_found, Then::Close).await,
                "404",
                Some("404"),
            ),
            (
                UNREACHED_LIMITS,
                "http",
                raw_upstream(invalid, Then::Close).await,
                "600",
                Some("600"),
            ),
        ] {
            let url = format!("{scheme}://{address}/?key=secret");

            let (error_type, status_code) = failed_attempt(limits, &url).await;

            assert_eq!(error_type, error, "{url}");
            assert_eq!(status_code.as_deref(), status, "{url} {error}");
        }
    }

    #[tokio::test]
    async fn an_attempt_cut_off_by_a_cancelled_request_is_an_error_in_its_span_and_metric() {
        let (_logs, spans) = Logs::capture_with_spans(Level::INFO);
        let silent = raw_upstream("", Then::Stall).await;
        let measured = Measured::start();
        let client = measured.client(UNREACHED_LIMITS);
        let url = format!("http://{silent}/");
        let calling = get(async move || Ok::<_, Error>(client.get(&url).send().await?.status));
        // The request times out long before the call would.
        let router = with_middleware(
            Duration::from_millis(500),
            LARGE,
            Stopping::default(),
            None,
            Router::new().route("/call", calling),
        );

        send(router, request("GET", "/call")).await;

        let spans = spans.take();
        let [attempt] = client_spans(&spans)[..] else {
            panic!("{spans:?}");
        };
        assert_eq!(attempt.status, Status::error(""));
        let error = attribute(attempt, "error.type");
        assert_eq!(error.as_deref(), Some("cancelled"));
        let series = measured.only_attempts();
        let port = silent.port().to_string();
        let expected = [
            ("error.type", "cancelled"),
            ("http.request.method", "GET"),
            ("server.address", "127.0.0.1"),
            ("server.port", &port),
        ];
        assert_eq!(series.labels, labels(&expected));
        // In seconds, from when the attempt started until the request timeout cut it off.
        assert!(series.seconds > 0.25, "{series:?}");
        assert!(series.seconds < 5.0, "{series:?}");
    }

    #[tokio::test]
    async fn an_upstream_can_have_the_headers_turned_off_and_still_have_spans() {
        let (_logs, spans) = Logs::capture_with_spans(Level::INFO);
        let upstream = upstream(ResponseTemplate::new(200)).await;
        let router = router_sending(&upstream, |url| {
            let name = HeaderName::from_static("x-correlation-id");
            Client::new(Limits::default(), None)
                .without_context_headers()
                .get(url)
                // What a handler sets itself is still sent.
                .header(name, HeaderValue::from_static("own"))
        });
        let parent = format!("00-{TRACE_ID}-{PARENT_ID}-01");
        let headers = [("traceparent", &*parent), ("tracestate", "vendor=a")];

        send(router, traced_request("/call", &headers)).await;

        assert_eq!(received(&upstream, "x-correlation-id").await, [["own"]]);
        for name in ["traceparent", "tracestate"] {
            assert_eq!(received(&upstream, name).await, [Vec::<String>::new()]);
        }
        assert_eq!(client_spans(&spans.take()).len(), 1);
    }

    #[tokio::test]
    async fn a_call_from_a_health_check_is_measured_and_sends_no_trace_context() {
        let (_logs, spans) = Logs::capture_with_spans(Level::INFO);
        let upstream = upstream(ResponseTemplate::new(200)).await;
        let measured = Measured::start();
        let client = measured.client(Limits::default());
        let url = upstream.uri();
        let checking = get(async move || Ok::<_, Error>(client.get(&url).send().await?.status));
        let router = router_with(Router::new().route("/readyz", checking));
        let parent = format!("00-{TRACE_ID}-{PARENT_ID}-01");
        let headers = [("traceparent", &*parent), ("x-correlation-id", "probe")];

        send(router, traced_request("/readyz", &headers)).await;

        assert_eq!(received(&upstream, "x-correlation-id").await, [["probe"]]);
        let traceparent = received(&upstream, "traceparent").await;
        assert_eq!(traceparent, [Vec::<String>::new()]);
        assert!(spans.take().is_empty());
        // Unlike the health check itself, it is traffic of the upstream.
        assert_eq!(measured.attempts().len(), 1);
    }

    #[tokio::test]
    async fn every_attempt_is_measured_with_the_standard_labels() {
        let _logs = Logs::capture(Level::INFO);
        let measured = Measured::start();
        let ok = ResponseTemplate::new(200);
        let unavailable = ResponseTemplate::new(503).insert_header("retry-after", "1");
        let upstream = upstream_in_turn(unavailable, ok).await;
        let address = *upstream.address();
        let url = format!("http://secret-user:secret-pass@{address}/stock/42?key=secret#secret");
        let router = router_calling(measured.client(Limits::default()), &url);

        send(router, request("GET", "/any")).await;

        let [failed, succeeded] = &measured.attempts()[..] else {
            panic!("{:?}", measured.attempts());
        };
        let port = address.port().to_string();
        let shared = [
            ("http.request.method", "GET"),
            ("network.protocol.version", "1.1"),
            ("server.address", "127.0.0.1"),
            ("server.port", &port),
        ];
        let mut expected = shared.to_vec();
        expected.push(("http.response.status_code", "200"));
        expected.sort_unstable();
        assert_eq!(succeeded.labels, labels(&expected));
        assert_eq!(succeeded.requests, 1);
        let mut expected = shared.to_vec();
        expected.extend([("error.type", "503"), ("http.response.status_code", "503")]);
        expected.sort_unstable();
        assert_eq!(failed.labels, labels(&expected));
        assert_eq!(failed.requests, 1);
        // Without the wait of a second between them.
        let seconds = failed.seconds + succeeded.seconds;
        assert!(seconds < 1.0, "{seconds}");
    }

    #[tokio::test]
    async fn attempts_are_measured_although_the_request_is_not_sampled() {
        let (_logs, spans) = Logs::capture_with_spans(Level::INFO);
        let measured = Measured::start();
        let upstream = upstream(ResponseTemplate::new(503)).await;
        let router = router_calling(measured.client(Limits::default()), &upstream.uri());
        let parent = format!("00-{TRACE_ID}-{PARENT_ID}-00");

        send(router, traced_request("/any", &[("traceparent", &parent)])).await;

        assert!(spans.take().is_empty());
        let series = measured.only_attempts();
        assert_eq!(series.requests, 3);
    }

    #[tokio::test]
    async fn methods_that_opentelemetry_does_not_know_reach_no_series_or_span() {
        let (_logs, spans) = Logs::capture_with_spans(Level::INFO);
        let measured = Measured::start();
        let upstream = upstream(ResponseTemplate::new(200)).await;

        for method in ["BREW", "WHEN"] {
            let method: Method = method.parse().unwrap();
            let router = router_sending(&upstream, |url| {
                measured
                    .client(Limits::default())
                    .request(method.clone(), url)
            });
            send(router, request("GET", "/call")).await;
        }

        let series = measured.only_attempts();
        assert_eq!(series.requests, 2);
        assert_eq!(series.label("http.request.method"), Some("_OTHER"));
        let spans = spans.take();
        let attempts = client_spans(&spans);
        assert_eq!(attempts.len(), 2);
        for attempt in attempts {
            let method = attribute(attempt, "http.request.method");
            assert_eq!(method.as_deref(), Some("_OTHER"));
            assert_eq!(attribute(attempt, "http.request.method_original"), None);
        }
    }

    #[tokio::test]
    async fn attempts_are_measured_in_seconds_with_the_recommended_buckets() {
        let _logs = Logs::capture(Level::INFO);
        let measured = Measured::start();
        let upstream = upstream(ResponseTemplate::new(200)).await;
        let router = router_calling(measured.client(Limits::default()), &upstream.uri());

        send(router, request("GET", "/any")).await;

        measured.provider.force_flush().unwrap();
        let exports = measured.exporter.get_finished_metrics().unwrap();
        let metric = exports
            .last()
            .unwrap()
            .scope_metrics()
            .flat_map(|scope| scope.metrics())
            .find(|metric| metric.name() == "http.client.request.duration")
            .expect("the histogram of attempts");
        assert_eq!(metric.unit(), "s");
        let AggregatedMetrics::F64(MetricData::Histogram(histogram)) = metric.data() else {
            panic!("{metric:?}");
        };
        let bounds: Vec<_> = histogram
            .data_points()
            .flat_map(|point| point.bounds())
            .collect();
        assert_eq!(
            bounds,
            [
                0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0
            ]
        );
    }

    /// Delays the start or the end of every span, as a slow exporter can.
    #[derive(Debug)]
    struct SlowSpans {
        start: Duration,
        end: Duration,
    }

    impl SpanProcessor for SlowSpans {
        fn on_start(&self, _: &mut opentelemetry_sdk::trace::Span, _: &opentelemetry::Context) {
            std::thread::sleep(self.start);
        }

        fn on_end(&self, _: SpanData) {
            std::thread::sleep(self.end);
        }

        fn force_flush(&self) -> OTelSdkResult {
            Ok(())
        }

        fn shutdown_with_timeout(&self, _: Duration) -> OTelSdkResult {
            Ok(())
        }
    }

    #[tokio::test]
    async fn an_attempt_is_measured_for_as_long_as_its_span_lasts() {
        let delay = Duration::from_millis(200);
        // One end at a time, because a measurement that misses one delay and counts the other
        // would have the right length.
        for (start, end) in [(delay, Duration::ZERO), (Duration::ZERO, delay)] {
            let exporter = InMemorySpanExporter::default();
            let provider = SdkTracerProvider::builder()
                .with_span_processor(SlowSpans { start, end })
                .with_simple_exporter(exporter.clone())
                .build();
            let _logs = Logs::capture_for(Level::INFO, &provider);
            let spans = Spans(exporter);
            let measured = Measured::start();
            let upstream = upstream(ResponseTemplate::new(200)).await;
            let router = router_calling(measured.client(Limits::default()), &upstream.uri());

            send(router, request("GET", "/any")).await;

            let spans = spans.take();
            let [attempt] = client_spans(&spans)[..] else {
                panic!("{spans:?}");
            };
            let lasted = attempt.end_time.duration_since(attempt.start_time).unwrap();
            let measured = measured.only_attempts().seconds;
            let difference = (measured - lasted.as_secs_f64()).abs();
            assert!(
                difference < delay.as_secs_f64() / 2.0,
                "start {start:?}, end {end:?}: measured {measured} s, the span lasted {lasted:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_attempt_for_a_virtual_host_is_named_after_its_host_header() {
        let (_logs, spans) = Logs::capture_with_spans(Level::INFO);
        let upstream = upstream(ResponseTemplate::new(200)).await;
        let port = upstream.address().port().to_string();

        for (host, address, port) in [
            ("inventory.internal:8443", "inventory.internal", "8443"),
            // Without a port, it is the default one of the scheme.
            ("billing.internal", "billing.internal", "80"),
            ("[::1]:9000", "::1", "9000"),
            // Not a host, so the URL says more.
            ("not a host", "127.0.0.1", &port),
        ] {
            let measured = Measured::start();
            let router = router_sending(&upstream, |url| {
                let host = HeaderValue::from_static(host);
                measured
                    .client(Limits::default())
                    .get(url)
                    .header(header::HOST, host)
            });

            send(router, request("GET", "/call")).await;

            let series = measured.only_attempts();
            let labelled = ["server.address", "server.port"].map(|name| series.label(name));
            assert_eq!(labelled, [Some(address), Some(port)], "{host}");
            let spans = spans.take();
            let [attempt] = client_spans(&spans)[..] else {
                panic!("{spans:?}");
            };
            let named = ["server.address", "server.port"].map(|name| attribute(attempt, name));
            assert_eq!(named, [Some(address.to_owned()), Some(port.to_owned())]);
        }
    }

    /// The lines at `WARN`, after checking that no line of any level has anything secret.
    fn warnings(logs: &Logs) -> Vec<Value> {
        let lines = logs.take();
        for line in &lines {
            assert!(!line.to_string().contains("secret"), "{line}");
        }
        lines
            .into_iter()
            .filter(|line| line["level"] == "WARN")
            .collect()
    }

    fn secret_url(upstream: impl fmt::Display) -> String {
        format!("http://secret-user:secret-pass@{upstream}/secret-path?key=secret")
    }

    #[tokio::test]
    async fn a_call_that_needed_a_retry_logs_one_warning_when_it_ends() {
        for (last, status) in [(200, 200), (500, 500), (503, 503)] {
            let logs = Logs::capture(Level::TRACE);
            let unavailable = ResponseTemplate::new(503).set_body_string("secret");
            let then = ResponseTemplate::new(last).set_body_string("secret");
            let upstream = upstream_in_turn(unavailable, then).await;
            let url = secret_url(upstream.address());

            let router = router_calling(Client::new(Limits::default(), None), &url);
            let response = send(router, request("GET", "/any")).await;

            let lines = warnings(&logs);
            // A 5xx that the handler passes on makes its request line an `ERROR`, not a `WARN`.
            assert_eq!(lines.len(), 1, "{lines:?}");
            let line = &lines[0];
            assert_eq!(line["message"], "upstream call retried");
            assert_eq!(line["upstream"], upstream.address().to_string());
            let attempts = upstream.received_requests().await.unwrap().len();
            assert_eq!(line["attempts"], attempts);
            assert_eq!(line["http_response_status_code"], status);
            assert_eq!(line.get("error"), None, "{line}");
            assert_eq!(line["request_id"], header(&response, "x-request-id"));
        }
    }

    #[tokio::test]
    async fn the_warning_has_the_error_of_a_call_that_still_failed() {
        let logs = Logs::capture(Level::TRACE);
        let refused = refusing_address().await;
        let router = router_calling(Client::new(UNREACHED_LIMITS, None), &secret_url(refused));

        send(router, request("GET", "/any")).await;

        let lines = warnings(&logs);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["upstream"], refused.to_string());
        assert_eq!(lines[0]["attempts"], 3);
        assert_eq!(lines[0].get("http_response_status_code"), None);
        let error = lines[0]["error"].as_str().unwrap();
        assert!(error.contains("Connection refused"), "{error}");
    }

    #[tokio::test]
    async fn a_call_that_did_not_need_a_retry_logs_no_warning() {
        let logs = Logs::capture(Level::TRACE);

        for (status, retry_after) in [(200, "0"), (500, "0"), (503, "3600")] {
            let response = ResponseTemplate::new(status).insert_header("retry-after", retry_after);
            let upstream = upstream(response).await;
            let url = secret_url(upstream.address());
            let router = router_calling(Client::new(Limits::default(), None), &url);

            send(router, request("GET", "/any")).await;

            assert_eq!(warnings(&logs), Vec::<Value>::new(), "{status}");
        }
    }

    #[tokio::test]
    async fn a_retried_call_that_is_cancelled_still_logs_its_warning() {
        let logs = Logs::capture(Level::TRACE);
        let answers = vec![
            (UNAVAILABLE.to_owned(), Then::Close),
            (String::new(), Then::Stall),
        ];
        let (upstream, _) = raw_upstream_in_turn(answers).await;
        let url = secret_url(upstream);
        let client = Client::new(UNREACHED_LIMITS, None);
        let calling = get(async move || Ok::<_, Error>(client.get(&url).send().await?.status));
        // The request times out long before the call would.
        let request_timeout = Duration::from_secs(1);
        let router = with_middleware(
            request_timeout,
            LARGE,
            Stopping::default(),
            None,
            Router::new().route("/call", calling),
        );

        let response = send(router, request("GET", "/call")).await;

        assert_eq!(response.status(), 503);
        let lines = warnings(&logs);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["attempts"], 2);
        assert_eq!(lines[0]["error"], "the call was cancelled");
        assert_eq!(lines[0]["request_id"], header(&response, "x-request-id"));
    }

    /// What an upstream does with its connection after it has sent its answer.
    #[derive(Clone, Copy, Debug)]
    enum Then {
        Stall,
        Close,
        Reset,
    }

    /// An upstream that reads the start of each request, sends `answer` as it is, and then does
    /// what `then` says. Returns its address.
    async fn raw_upstream(answer: impl Into<String>, then: Then) -> SocketAddr {
        raw_upstream_in_turn(vec![(answer.into(), then)]).await.0
    }

    /// An upstream like [`raw_upstream`], with one of `answers` for each connection in turn, and
    /// the last one for every later connection. Also returns how many connections it has had.
    async fn raw_upstream_in_turn(answers: Vec<(String, Then)>) -> (SocketAddr, Arc<AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let accepted = connections.clone();
        tokio::spawn(async move {
            let mut stalled = Vec::new();
            loop {
                let (mut connection, _) = listener.accept().await.unwrap();
                let turn = accepted.fetch_add(1, Ordering::SeqCst);
                let (answer, then) = &answers[turn.min(answers.len() - 1)];
                let _ = connection.read(&mut [0; 4096]).await.unwrap();
                connection.write_all(answer.as_bytes()).await.unwrap();
                match then {
                    Then::Stall => stalled.push(connection),
                    Then::Close => {}
                    Then::Reset => connection.set_zero_linger().unwrap(),
                }
            }
        });
        (address, connections)
    }

    /// An address that refuses connections.
    async fn refusing_address() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap()
    }

    /// Limits that no test reaches.
    const UNREACHED_LIMITS: Limits = Limits {
        connection_timeout: LONG,
        attempt_timeout: LONG,
        call_timeout: LONG,
        response_body: LARGE,
        attempts: 3,
    };

    /// Calls `url` from a handler, and checks that the client gets only the standard error, and
    /// that the request line has `cause`. No line of any level may have what the tests call
    /// secret. Returns the whole error in the request line.
    async fn assert_call_fails(
        limits: Limits,
        path: &str,
        url: &str,
        status: u16,
        title: &str,
        cause: &str,
    ) -> String {
        let logs = Logs::capture(Level::TRACE);
        let sending = send(
            router_calling(Client::new(limits, None), url),
            request("GET", path),
        );
        // Fails instead of hanging if a limit does not work.
        let response = tokio::time::timeout(Duration::from_secs(5), sending)
            .await
            .expect("the call should end");

        let lines = logs.take();
        for line in &lines {
            assert!(!line.to_string().contains("secret"), "{line}");
        }
        let line = lines
            .iter()
            .find(|line| line["message"] == "http request")
            .unwrap();
        let error = line["error"].as_str().unwrap_or_default();
        assert_eq!(line["http_response_status_code"], status, "{line}");
        assert_eq!(line["level"], "ERROR", "{line}");
        assert!(error.contains(cause), "{cause:?} is not in {line}");
        let body = error_body(response, status, title).await;
        assert_eq!(field_names(&body), ["request_id", "status", "title"]);
        error.to_owned()
    }

    async fn assert_times_out(limits: Limits, url: &str, cause: &str) {
        assert_call_fails(limits, "/any", url, 504, "Gateway Timeout", cause).await;
    }

    async fn assert_bad_gateway(limits: Limits, path: &str, url: &str, cause: &str) -> String {
        assert_call_fails(limits, path, url, 502, "Bad Gateway", cause).await
    }

    #[test]
    fn a_call_has_limits_by_default() {
        let limits = Limits::default();

        assert_eq!(limits.connection_timeout, Duration::from_secs(1));
        assert_eq!(limits.attempt_timeout, Duration::from_secs(2));
        assert_eq!(limits.call_timeout, Duration::from_secs(7));
        assert_eq!(limits.response_body, 1_048_576);
        assert_eq!(limits.attempts, 3);
    }

    #[tokio::test]
    async fn an_upstream_that_does_not_answer_in_time_is_a_504() {
        let silent = raw_upstream("", Then::Stall).await;

        let limits = Limits {
            attempt_timeout: SHORT,
            ..UNREACHED_LIMITS
        };
        let cause = format!("call to {silent} failed: the attempt timed out");
        assert_times_out(limits, &format!("http://{silent}/"), &cause).await;

        let limits = Limits {
            call_timeout: SHORT,
            ..UNREACHED_LIMITS
        };
        let cause = format!("call to {silent} failed: the call timed out");
        assert_times_out(limits, &format!("http://{silent}/"), &cause).await;
    }

    /// The upstream accepts the connection but never answers the TLS handshake, which is part of
    /// connecting.
    #[tokio::test]
    async fn a_connection_that_takes_too_long_is_a_504() {
        let silent = raw_upstream("", Then::Stall).await;

        let limits = Limits {
            connection_timeout: SHORT,
            ..UNREACHED_LIMITS
        };
        let cause = format!("call to {silent} failed: error sending request");
        assert_times_out(limits, &format!("https://{silent}/"), &cause).await;
    }

    #[tokio::test]
    async fn a_body_that_stalls_after_its_headers_is_a_504() {
        let answer = "HTTP/1.1 200 OK\r\ncontent-length: 20\r\n\r\nsecret";
        let stalled = raw_upstream(answer, Then::Stall).await;

        let limits = Limits {
            attempt_timeout: SHORT,
            ..UNREACHED_LIMITS
        };
        let cause = "the attempt timed out";
        assert_times_out(limits, &format!("http://{stalled}/"), cause).await;
    }

    #[tokio::test]
    async fn a_connection_that_is_refused_reset_or_cut_off_is_a_502() {
        let refused = refusing_address().await;
        let reset = raw_upstream("", Then::Reset).await;
        let answer = "HTTP/1.1 200 OK\r\ncontent-length: 20\r\n\r\nsecret";
        let cut_off = raw_upstream(answer, Then::Close).await;
        let malformed = raw_upstream("secret\r\n\r\n", Then::Close).await;

        for (address, cause) in [
            (refused, "Connection refused"),
            (reset, "Connection reset"),
            (cut_off, "error decoding response body"),
            (malformed, "error sending request"),
        ] {
            // None of the parts called secret may be logged.
            let url = format!("http://secret-user:secret-pass@{address}/secret-path?key=secret");
            let error = assert_bad_gateway(UNREACHED_LIMITS, "/any", &url, cause).await;
            let start = format!("call to {address} failed: ");
            assert!(error.starts_with(&start), "{error}");
        }
    }

    const UNAVAILABLE: &str =
        "HTTP/1.1 503 Service Unavailable\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
    const OK: &str = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok";

    #[tokio::test]
    async fn a_failed_connection_or_a_slow_attempt_is_tried_again() {
        let _logs = Logs::capture(Level::INFO);
        let cut_off = "HTTP/1.1 200 OK\r\ncontent-length: 20\r\n\r\nhalf";
        let failures = [
            // Reset and closed before the response, and in the middle of the body.
            ("", Then::Reset),
            ("", Then::Close),
            (cut_off, Then::Close),
            (cut_off, Then::Reset),
            // Silent, and stalled after the headers.
            ("", Then::Stall),
            (cut_off, Then::Stall),
            // Whatever the status of the response that was lost.
            (
                "HTTP/1.1 500 Internal Server Error\r\ncontent-length: 20\r\n\r\nhalf",
                Then::Close,
            ),
        ];

        for (answer, then) in failures {
            let answers = vec![(answer.to_owned(), then), (OK.to_owned(), Then::Close)];
            let (upstream, connections) = raw_upstream_in_turn(answers).await;
            let limits = Limits {
                attempt_timeout: Duration::from_millis(500),
                ..UNREACHED_LIMITS
            };
            let router = router_calling(Client::new(limits, None), &format!("http://{upstream}/"));

            let response = send(router, request("GET", "/any")).await;

            assert_eq!(response.status(), 200, "{answer:?} {then:?}");
            assert_eq!(connections.load(Ordering::SeqCst), 2, "{answer:?} {then:?}");
        }
    }

    /// Another attempt would get the same answer.
    #[tokio::test]
    async fn a_response_that_cannot_be_read_is_not_asked_for_again() {
        let _logs = Logs::capture(Level::INFO);
        let limits = Limits {
            response_body: 10,
            ..UNREACHED_LIMITS
        };

        for answer in [
            "HTTP/1.1 200 OK\r\ncontent-length: 11\r\n\r\n",
            "HTTP/1.1 503 Service Unavailable\r\ncontent-length: 11\r\n\r\n",
            "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\nb\r\nhello world\r\n",
            "nonsense\r\n\r\n",
            "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\nzz\r\n",
        ] {
            let answers = vec![(answer.to_owned(), Then::Stall)];
            let (upstream, connections) = raw_upstream_in_turn(answers).await;
            let router = router_calling(Client::new(limits, None), &format!("http://{upstream}/"));

            let response = send(router, request("GET", "/any")).await;

            assert_eq!(response.status(), 502, "{answer:?}");
            assert_eq!(connections.load(Ordering::SeqCst), 1, "{answer:?}");
        }
    }

    #[tokio::test]
    async fn a_failed_call_is_not_sent_again() {
        let _logs = Logs::capture(Level::INFO);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let limits = Limits {
            attempts: 1,
            ..UNREACHED_LIMITS
        };
        let router = router_calling(Client::new(limits, None), &url);

        let exchange = async {
            let calling = tokio::spawn(send(router, request("GET", "/any")));
            let (mut connection, _) = listener.accept().await.unwrap();
            assert_ne!(connection.read(&mut [0; 4096]).await.unwrap(), 0);
            connection.set_zero_linger().unwrap();
            drop(connection);

            let second = tokio::time::timeout(SHORT, listener.accept()).await;
            assert!(second.is_err(), "the client connected again");
            assert_eq!(calling.await.unwrap().status(), 502);
        };
        // Fails instead of hanging if the client never connects.
        tokio::time::timeout(Duration::from_secs(5), exchange)
            .await
            .expect("the call should end");
    }

    /// The library would log the path and query string of such a request.
    #[tokio::test]
    async fn a_connect_request_is_a_502_and_its_url_is_not_logged() {
        let address = raw_upstream("", Then::Close).await;
        let url = format!("http://{address}/secret-path?key=secret");

        let cause = format!("call to {address} failed: CONNECT is not supported");
        assert_bad_gateway(UNREACHED_LIMITS, "/connect", &url, &cause).await;
    }

    /// The library would send only a part of such credentials, or leave them in the URL, which it
    /// logs.
    #[tokio::test]
    async fn credentials_that_are_not_utf_8_are_a_502_and_are_not_logged() {
        let address = raw_upstream("", Then::Close).await;

        for credentials in [
            "secret%FF",
            "secret%FF:secret",
            ":secret%FF",
            "user:secret%FF",
        ] {
            let url = format!("http://{credentials}@{address}/");
            let cause = "the credentials in the URL are not valid UTF-8";
            assert_bad_gateway(UNREACHED_LIMITS, "/any", &url, cause).await;
        }
    }

    #[tokio::test]
    async fn a_url_that_cannot_be_called_is_a_502_and_is_not_logged() {
        for url in ["secret", "ftp://upstream/secret", "http://user:secret@/"] {
            assert_bad_gateway(UNREACHED_LIMITS, "/any", url, "builder error").await;
        }
    }

    #[tokio::test]
    async fn an_upstream_gets_the_decoded_credentials_of_the_url() {
        let _logs = Logs::capture(Level::INFO);
        let upstream = upstream(ResponseTemplate::new(200)).await;
        let url = format!("http://us%C3%A9r:p%40ss@{}/", upstream.address());

        let router = router_calling(Client::new(UNREACHED_LIMITS, None), &url);
        let response = send(router, request("GET", "/any")).await;

        assert_eq!(response.status(), 200);
        let received = upstream.received_requests().await.unwrap();
        // `usér:p@ss` in Base64.
        assert_eq!(
            received[0].headers["authorization"],
            "Basic dXPDqXI6cEBzcw=="
        );
    }

    #[tokio::test]
    async fn a_response_body_over_the_limit_is_a_502() {
        let limits = Limits {
            response_body: 10,
            ..UNREACHED_LIMITS
        };
        let cause = "the response body is over the limit of 10 bytes";
        // Rejected by its length alone: the body never arrives.
        let declared = "HTTP/1.1 200 OK\r\ncontent-length: 11\r\n\r\n";
        let declared = raw_upstream(declared, Then::Stall).await;
        let undeclared =
            "HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n6\r\nsecret\r\n5\r\nsecre\r\n";
        let undeclared = raw_upstream(undeclared, Then::Stall).await;

        for address in [declared, undeclared] {
            assert_bad_gateway(limits, "/any", &format!("http://{address}/"), cause).await;
        }
    }

    #[tokio::test]
    async fn a_response_body_of_exactly_the_limit_is_accepted() {
        let _logs = Logs::capture(Level::INFO);
        let limits = Limits {
            response_body: 10,
            ..UNREACHED_LIMITS
        };
        let upstream = upstream(ResponseTemplate::new(200).set_body_string("0123456789")).await;

        let router = router_calling(Client::new(limits, None), &upstream.uri());
        let response = send(router, request("GET", "/any")).await;

        assert_eq!(response.status(), 200);
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(body, "0123456789");
    }

    #[tokio::test]
    async fn an_upstream_gets_the_method_header_and_body_of_the_handler() {
        let _logs = Logs::capture(Level::INFO);
        let upstream = upstream(ResponseTemplate::new(201)).await;
        let url = format!("{}/orders/42?dry-run=1", upstream.uri());
        let client = Client::new(UNREACHED_LIMITS, None);
        let router = router_with(Router::new().route(
            "/call",
            get(async move || {
                let name = HeaderName::from_static("idempotency-key");
                let response = client
                    .request(Method::PUT, &url)
                    .header(name, HeaderValue::from_static("abc"))
                    .body("two books")
                    .send()
                    .await?;
                Ok::<_, Error>(response.status)
            }),
        ));

        let response = send(router, request("GET", "/call")).await;

        assert_eq!(response.status(), 201);
        let received = upstream.received_requests().await.unwrap();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].method, "PUT");
        assert_eq!(received[0].url.path(), "/orders/42");
        assert_eq!(received[0].url.query(), Some("dry-run=1"));
        assert_eq!(received[0].headers["idempotency-key"], "abc");
        assert_eq!(received[0].body, b"two books");
    }

    #[tokio::test]
    async fn a_head_response_that_describes_a_large_body_is_accepted() {
        let _logs = Logs::capture(Level::INFO);
        let answer = "HTTP/1.1 200 OK\r\ncontent-length: 2000000\r\n\r\n";
        let url = format!("http://{}/", raw_upstream(answer, Then::Stall).await);
        let client = Client::new(Limits::default(), None);
        let router = router_with(Router::new().route(
            "/call",
            get(async move || {
                let response = client.request(Method::HEAD, &url).send().await?;
                Ok::<_, Error>(
                    response.headers[header::CONTENT_LENGTH]
                        .clone()
                        .as_bytes()
                        .to_vec(),
                )
            }),
        ));

        let response = send(router, request("GET", "/call")).await;

        assert_eq!(response.status(), 200);
        let body = to_bytes(response.into_body(), 1024).await.unwrap();
        assert_eq!(body, "2000000");
    }

    #[tokio::test]
    async fn a_status_that_the_handler_does_not_want_is_a_502() {
        for status in [302, 404, 503] {
            let response = ResponseTemplate::new(status).set_body_string("secret");
            let upstream = upstream(response).await;
            let cause = format!(
                "call to {} failed: the status is {status}",
                upstream.address()
            );
            let url = format!("{}/secret?key=secret", upstream.uri());

            assert_bad_gateway(UNREACHED_LIMITS, "/success", &url, &cause).await;
        }

        let _logs = Logs::capture(Level::INFO);
        let upstream = upstream(ResponseTemplate::new(204)).await;
        let router = router_calling(Client::new(UNREACHED_LIMITS, None), &upstream.uri());
        let response = send(router, request("GET", "/success")).await;
        assert_eq!(response.status(), 204);
    }

    /// Runs itself in a child process, because changing the environment affects every thread.
    #[test]
    fn a_call_ignores_proxy_variables() {
        const CHILD: &str = "PROXY_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let runtime = Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(async {
                let _logs = Logs::capture(Level::INFO);
                let upstream = upstream(ResponseTemplate::new(200)).await;
                let router = router_calling(Client::new(Limits::default(), None), &upstream.uri());
                let response = send(router, request("GET", "/any")).await;
                assert_eq!(response.status(), 200);
            });
            return;
        }

        let name = std::thread::current().name().unwrap().to_owned();
        let mut child = Command::new(std::env::current_exe().unwrap());
        child.args([&name, "--exact"]).env(CHILD, "1");
        for variable in ["http_proxy", "https_proxy", "all_proxy"] {
            // Nothing listens on port 1.
            child.env(variable, "http://127.0.0.1:1");
            child.env(variable.to_uppercase(), "http://127.0.0.1:1");
        }
        child.env_remove("no_proxy").env_remove("NO_PROXY");
        let output = child.output().unwrap();

        assert!(output.status.success(), "{output:?}");
    }

    #[test]
    fn a_panic_outside_a_request_is_logged_without_ids() {
        let logs = Logs::capture(Level::ERROR);

        for (panic, error) in [
            ((|| panic!("broken")) as fn(), "broken"),
            (|| panic!("broken {}", 42), "broken 42"),
            (|| std::panic::panic_any(42), "unknown panic"),
        ] {
            {
                let _reporting = PanicReporting::start();
                std::panic::catch_unwind(panic).unwrap_err();
            }

            let line = logs.take_one();
            assert_eq!(line["level"], "ERROR");
            assert_eq!(line["message"], "panic");
            assert_eq!(line["error"], error);
            assert_location(&line);
            assert!(line.get("request_id").is_none(), "{line}");
            assert!(line.get("correlation_id").is_none(), "{line}");
        }
    }

    /// Runs itself in a child process, because a process cannot read its own stderr.
    #[test]
    fn only_panics_that_are_not_reported_print_plain_text() {
        const CHILD: &str = "PANIC_OUTPUT_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let logs = Logs::capture(Level::TRACE);
            let reporting = PanicReporting::start();
            std::panic::catch_unwind(|| panic!("a reported panic")).unwrap_err();
            assert_eq!(logs.take_one()["error"], "a reported panic");
            drop(reporting);

            // What a failing assertion in another test does.
            std::panic::catch_unwind(|| panic!("a failed assertion")).unwrap_err();
            assert!(logs.take().is_empty());
            return;
        }

        let name = std::thread::current().name().unwrap().to_owned();
        let output = Command::new(std::env::current_exe().unwrap())
            .args([&name, "--exact", "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();

        assert!(output.status.success(), "{output:?}");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("a failed assertion"), "{stderr}");
        assert!(!stderr.contains("a reported panic"), "{stderr}");
    }

    /// What `GET /openapi.json` of this router returns.
    async fn description(router: Router) -> Value {
        let response = send(router, request("GET", "/openapi.json")).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(header(&response, "content-type"), "application/json");
        let body = to_bytes(response.into_body(), LARGE).await.unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    #[tokio::test]
    async fn the_description_is_openapi_3_1_about_this_package_only() {
        let _logs = Logs::capture(Level::INFO);

        let description = description(router()).await;

        assert_eq!(description["openapi"], "3.1.0");
        // Nothing else, such as a contact or licence.
        assert_eq!(
            description["info"],
            serde_json::json!({
                "title": env!("CARGO_PKG_NAME"),
                "version": env!("CARGO_PKG_VERSION"),
            })
        );
        assert!(description.get("servers").is_none(), "{description}");
    }

    #[tokio::test]
    async fn the_description_has_the_greeting_and_the_health_checks_but_not_itself() {
        let _logs = Logs::capture(Level::INFO);

        let description = description(router()).await;

        let operations: Vec<_> = operations(&description)
            .into_iter()
            .map(|(name, operation)| {
                let id = operation["operationId"].as_str().unwrap();
                (name, id.to_owned(), operation["tags"].clone())
            })
            .collect();
        let health = serde_json::json!(["Health checks"]);
        for expected in [
            ("get /".to_owned(), "greet".to_owned(), Value::Null),
            ("get /livez".to_owned(), "livez".to_owned(), health.clone()),
            ("get /readyz".to_owned(), "readyz".to_owned(), health),
        ] {
            assert!(operations.contains(&expected), "{operations:?}");
        }
        assert!(description["paths"].get("/openapi.json").is_none());
    }

    #[tokio::test]
    async fn a_request_for_the_description_is_logged_traced_and_measured() {
        let (logs, spans) = Logs::capture_with_spans(Level::INFO);
        let measured = Measured::start();

        send(measured.router(), request("GET", "/openapi.json")).await;

        let line = logs.take_one();
        assert_eq!(line["level"], "INFO", "{line}");
        assert_eq!(line["http_route"], "/openapi.json");
        assert_eq!(line["http_response_status_code"], 200);
        assert_eq!(spans.take_one().name, "GET /openapi.json");
        let series = measured.series();
        assert_eq!(series.len(), 1, "{series:?}");
        assert_eq!(series[0].label("http.route"), Some("/openapi.json"));
    }

    /// The committed copy of the description, for reviewers and client developers.
    const OPENAPI_FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/openapi.json");

    /// What `openapi.json` should hold: the description, over several lines so that a change to
    /// the API shows as a change to a few of them.
    async fn openapi_file_content() -> String {
        let _logs = Logs::capture(Level::INFO);
        let description = description(router()).await;
        serde_json::to_string_pretty(&description).unwrap() + "\n"
    }

    /// What `make openapi` runs. Ignored, so that `make test` never changes the file.
    /// The `Makefile` names this test: if it is renamed, the command fails until that name follows.
    #[tokio::test]
    #[ignore = "writes openapi.json: run `make openapi`"]
    async fn write_openapi_json() {
        std::fs::write(OPENAPI_FILE, openapi_file_content().await).unwrap();
    }

    #[tokio::test]
    async fn openapi_json_is_up_to_date() {
        let expected = openapi_file_content().await;

        let committed = std::fs::read_to_string(OPENAPI_FILE).unwrap_or_else(|error| {
            panic!("cannot read openapi.json: {error}. Write it with `make openapi`.")
        });

        // Not `assert_eq!`, which would print both files.
        assert!(
            committed == expected,
            "openapi.json is out of date. Rewrite it with `make openapi`."
        );
    }

    /// The schema of this content of a response, following its reference.
    fn schema<'a>(
        description: &'a Value,
        path: &str,
        status: &str,
        content_type: &str,
    ) -> &'a Value {
        let response = &description["paths"][path]["get"]["responses"][status];
        let schema = &response["content"][content_type]["schema"];
        let reference = schema["$ref"].as_str().unwrap_or_else(|| {
            panic!("{path} {status} should refer to a shared schema: {response}")
        });
        description.pointer(&reference[1..]).unwrap()
    }

    #[tokio::test]
    async fn the_health_checks_describe_their_body() {
        let _logs = Logs::capture(Level::INFO);

        let description = description(router()).await;

        for path in ["/livez", "/readyz"] {
            let health = schema(&description, path, "200", "application/json");
            assert_eq!(health["type"], "object", "{health}");
            assert_eq!(health["required"], serde_json::json!(["status"]));
            assert_eq!(health["properties"]["status"]["type"], "string");
        }
    }

    #[tokio::test]
    async fn every_get_operation_is_also_described_for_head_without_a_body() {
        let _logs = Logs::capture(Level::INFO);

        let description = description_with_test_endpoints().await;

        for path in ["/", "/livez", "/readyz", "/test/orders/{id}"] {
            let get = &description["paths"][path]["get"];
            let head = &description["paths"][path]["head"];
            assert!(head.is_object(), "no HEAD {path}");
            // Unique, as OpenAPI requires.
            let id = get["operationId"].as_str().unwrap();
            assert_eq!(head["operationId"], format!("{id}-head"), "{path}");
            for same in ["tags", "parameters"] {
                assert_eq!(head[same], get[same], "{path} {same}");
            }
            let mut responses = get["responses"].clone();
            for response in responses.as_object_mut().unwrap().values_mut() {
                response.as_object_mut().unwrap().remove("content");
            }
            assert_eq!(head["responses"], responses, "{path}");
        }
        // Only `GET` is also served as `HEAD`.
        assert!(description["paths"]["/test/echo"].get("head").is_none());
    }

    /// Has a name that the operation ID of a `HEAD` operation must not repeat.
    #[utoipa::path(get, path = "/test/greet-head", responses((status = 200, description = "Done")))]
    async fn greet_head() {}

    #[tokio::test]
    async fn operation_ids_are_unique_whatever_a_handler_is_called() {
        let _logs = Logs::capture(Level::INFO);
        let endpoints = endpoints().routes(utoipa_axum::routes!(greet_head));

        let description = description(router_of(endpoints, LARGE)).await;

        let mut ids = HashSet::new();
        for (name, operation) in operations(&description) {
            let id = operation["operationId"].as_str().unwrap();
            assert!(ids.insert(id), "{name} repeats the operation ID {id}");
        }
    }

    /// Takes a body.
    #[utoipa::path(
        post,
        path = "/test/echo",
        request_body = String,
        responses((
            status = 200,
            description = "The body",
            body = String,
            content_type = "text/plain; charset=utf-8",
        )),
    )]
    async fn echo(body: String) -> String {
        body
    }

    /// Has a 404 of its own.
    #[utoipa::path(
        get,
        path = "/test/orders/{id}",
        params(("id" = u32, Path, description = "The order's number")),
        responses((
            status = 404,
            description = "There is no such order",
            body = Problem,
            content_type = PROBLEM_JSON,
        )),
    )]
    async fn find_order() -> Error {
        Error::NotFound { detail: None }
    }

    /// The real endpoints and test-only ones, which have what the real ones lack.
    fn endpoints_with_test_ones() -> OpenApiRouter<Stopping> {
        endpoints()
            .routes(utoipa_axum::routes!(echo))
            .routes(utoipa_axum::routes!(find_order))
    }

    /// These endpoints and their description, behind the real middleware.
    fn router_of(endpoints: OpenApiRouter<Stopping>, request_body_limit: usize) -> Router {
        let routes = api_description::into_router(endpoints).with_state(Stopping::default());
        with_middleware(LONG, request_body_limit, Stopping::default(), None, routes)
    }

    async fn description_with_test_endpoints() -> Value {
        description(router_of(endpoints_with_test_ones(), LARGE)).await
    }

    /// Every described operation, such as `get /livez`.
    fn operations(description: &Value) -> Vec<(String, &Value)> {
        let paths = description["paths"].as_object().unwrap();
        let operations = paths.iter().flat_map(|(path, item)| {
            let item = item.as_object().unwrap().iter();
            item.map(move |(method, operation)| (format!("{method} {path}"), operation))
        });
        operations.collect()
    }

    #[tokio::test]
    async fn every_described_response_has_both_id_headers() {
        let _logs = Logs::capture(Level::INFO);

        let description = description_with_test_endpoints().await;

        for (name, operation) in operations(&description) {
            for (status, response) in operation["responses"].as_object().unwrap() {
                for header in ["X-Request-ID", "X-Correlation-ID"] {
                    assert_eq!(
                        response["headers"][header]["schema"]["type"], "string",
                        "{name} {status} {header}: {response}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn every_operation_takes_an_optional_correlation_id() {
        let _logs = Logs::capture(Level::INFO);

        let description = description_with_test_endpoints().await;

        for (name, operation) in operations(&description) {
            let parameters = operation["parameters"].as_array().unwrap();
            let correlation_ids: Vec<_> = parameters
                .iter()
                .filter(|p| p["in"] == "header" && p["name"] == "X-Correlation-ID")
                .collect();
            assert_eq!(correlation_ids.len(), 1, "{name}: {parameters:?}");
            let parameter = correlation_ids[0];
            assert_eq!(parameter["required"], false, "{name}");
            // The values that ADR 0002 accepts.
            assert_eq!(
                parameter["schema"],
                serde_json::json!({
                    "type": "string",
                    "minLength": 1,
                    "maxLength": 128,
                    "pattern": "^[A-Za-z0-9._-]+$",
                })
            );
            let about = parameter["description"].as_str().unwrap();
            assert!(about.contains("invalid"), "{about}");
            assert!(about.contains("replaced"), "{about}");
        }
    }

    #[tokio::test]
    async fn every_operation_has_the_shared_errors_in_one_format() {
        let _logs = Logs::capture(Level::INFO);

        let description = description_with_test_endpoints().await;

        // Otherwise a description without request bodies would pass.
        assert!(description["paths"]["/test/echo"]["post"]["requestBody"].is_object());
        for (name, operation) in operations(&description) {
            // A response to `HEAD` has no body to describe.
            let is_head = name.starts_with("head ");
            let has_body = operation.get("requestBody").is_some();
            for (status, shared) in [("413", has_body), ("500", true), ("503", true)] {
                let response = &operation["responses"][status];
                assert_eq!(response.is_object(), shared, "{name} {status}: {response}");
                if shared && !is_head {
                    assert_eq!(
                        response["content"]["application/problem+json"]["schema"]["$ref"],
                        "#/components/schemas/Problem",
                        "{name} {status}: {response}"
                    );
                }
            }
        }
        let problem = &description["components"]["schemas"]["Problem"];
        assert_eq!(problem["type"], "object", "{problem}");
        assert_eq!(
            problem["required"],
            serde_json::json!(["request_id", "status", "title"])
        );
        let properties = &problem["properties"];
        assert_eq!(properties["request_id"]["type"], "string");
        assert_eq!(properties["status"]["type"], "integer");
        assert_eq!(properties["title"]["type"], "string");
        // Optional, but never `null`.
        assert_eq!(properties["detail"]["type"], "string");
    }

    #[tokio::test]
    async fn a_handlers_own_declaration_of_a_status_is_kept() {
        let _logs = Logs::capture(Level::INFO);

        let description = description_with_test_endpoints().await;

        let paths = &description["paths"];
        let shutting_down = &paths["/readyz"]["get"]["responses"]["503"];
        assert_eq!(
            shutting_down["description"],
            "The service is shutting down, or the request took too long"
        );
        let not_found = &paths["/test/orders/{id}"]["get"]["responses"]["404"];
        assert_eq!(not_found["description"], "There is no such order");
    }

    /// Sends the request, and checks that the router describes the status and content type of the
    /// response. `route` is the path as the description has it, such as `/orders/{id}`.
    async fn send_described(router: Router, route: &str, request: Request<Body>) -> Response<Body> {
        let method = request.method().clone();
        let description = description(router.clone()).await;
        let response = send(router, request).await;

        let operations = &description["paths"][route];
        let operation = &operations[method.as_str().to_lowercase()];
        assert!(operation.is_object(), "no operation {method} {route}");
        let status = response.status();
        let described = &operation["responses"][status.as_str()];
        assert!(
            described.is_object(),
            "{method} {route} does not describe the status {}",
            status.as_u16()
        );
        // A response to `HEAD` has the content type of the `GET` response, but no body to describe.
        let described = if method == Method::HEAD {
            &operations["get"]["responses"][status.as_str()]
        } else {
            described
        };
        match response.headers().get(header::CONTENT_TYPE) {
            Some(content_type) => {
                let content_type = content_type.to_str().unwrap();
                assert!(
                    described["content"].get(content_type).is_some(),
                    "{method} {route} {status} does not describe the content type {content_type}"
                );
            }
            None => assert!(
                described.get("content").is_none(),
                "{method} {route} {status} describes a body, but the response has no content type"
            ),
        }
        response
    }

    #[tokio::test]
    async fn an_endpoint_with_a_path_parameter_or_a_body_can_be_checked() {
        let _logs = Logs::capture(Level::INFO);
        let router = || router_of(endpoints_with_test_ones(), 4);
        let echo = |body: &'static str| Request::post("/test/echo").body(Body::from(body)).unwrap();

        for (route, request, status) in [
            ("/test/orders/{id}", request("GET", "/test/orders/7"), 404),
            ("/test/echo", echo("tea"), 200),
            ("/test/echo", echo("coffee"), 413),
        ] {
            let response = send_described(router(), route, request).await;

            assert_eq!(response.status(), status, "{route}");
        }
    }

    #[tokio::test]
    async fn every_response_of_the_shipped_endpoints_is_described() {
        let _logs = Logs::capture(Level::INFO);

        for (router, path, status) in [
            (router(), "/", 200),
            (router(), "/livez", 200),
            (router(), "/readyz", 200),
            (stopping_router(LONG), "/readyz", 503),
        ] {
            // Axum serves each of these as `HEAD` too.
            for method in ["GET", "HEAD"] {
                let response = send_described(router.clone(), path, request(method, path)).await;

                assert_eq!(response.status(), status, "{method} {path}");
            }
        }
    }

    /// Answers with a status that it does not declare.
    #[utoipa::path(get, path = "/test/teapot", responses((status = 200, description = "Tea")))]
    async fn teapot() -> StatusCode {
        StatusCode::IM_A_TEAPOT
    }

    /// Answers with a content type that it does not declare.
    #[utoipa::path(
        get,
        path = "/test/mislabelled",
        responses((status = 200, description = "An order", content_type = "application/json")),
    )]
    async fn mislabelled() -> &'static str {
        "not JSON"
    }

    fn router_with_wrong_descriptions() -> Router {
        let endpoints = endpoints()
            .routes(utoipa_axum::routes!(teapot))
            .routes(utoipa_axum::routes!(mislabelled));
        router_of(endpoints, LARGE)
    }

    #[tokio::test]
    #[should_panic(expected = "does not describe the status 418")]
    async fn an_undescribed_status_fails_the_check() {
        let _logs = Logs::capture(Level::INFO);

        let request = request("GET", "/test/teapot");
        send_described(router_with_wrong_descriptions(), "/test/teapot", request).await;
    }

    #[tokio::test]
    #[should_panic(expected = "does not describe the content type text/plain")]
    async fn an_undescribed_content_type_fails_the_check() {
        let _logs = Logs::capture(Level::INFO);

        let request = request("GET", "/test/mislabelled");
        send_described(
            router_with_wrong_descriptions(),
            "/test/mislabelled",
            request,
        )
        .await;
    }
}
