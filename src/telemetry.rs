//! Traces and metrics, pushed to an OpenTelemetry collector over OTLP: see ADR 0004.
//!
//! Handlers need nothing from here: spans that they create with `tracing` are exported too.

mod export_status;

use std::{
    collections::HashMap,
    mem::ManuallyDrop,
    str::FromStr,
    thread,
    time::{Duration, Instant},
};

use async_trait::async_trait;
use axum::{
    body::Bytes,
    extract::{MatchedPath, Request},
    http::{self, HeaderMap, HeaderValue, Method, StatusCode, Version, header},
};
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use opentelemetry::{
    Context, KeyValue,
    metrics::{Histogram, MeterProvider},
    propagation::TextMapPropagator,
    trace::{Status, TraceContextExt, TraceState, TracerProvider},
};
use opentelemetry_http::{HttpClient, HttpError};
use opentelemetry_otlp::{
    MetricExporter, Protocol, SpanExporter, WithExportConfig, WithHttpConfig,
};
use opentelemetry_proto::tonic::collector::{
    metrics::v1::ExportMetricsServiceResponse, trace::v1::ExportTraceServiceResponse,
};
use opentelemetry_sdk::{
    Resource,
    metrics::{PeriodicReader, SdkMeterProvider, Temporality},
    propagation::TraceContextPropagator,
    resource::TelemetryResourceDetector,
    trace::{
        BatchConfigBuilder, BatchSpanProcessor, Sampler, SdkTracer, SdkTracerProvider, SpanLimits,
    },
};
use prost::Message;
use tokio::{
    runtime::{Builder, Runtime},
    sync::oneshot,
};
use tracing::{Level, Span, Subscriber, subscriber::NoSubscriber};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::{Layer, filter::filter_fn, registry::LookupSpan};
use uuid::Uuid;

use export_status::{ExportStatus, LastFailure, Watched};

use crate::{
    error,
    headers::single_value,
    health,
    logging::{RequestIds, TraceIds},
};

/// The longest that a shutdown waits for the collector.
pub const FLUSH_LIMIT: Duration = Duration::from_secs(5);

/// How long one attempt to export can take. After this long, there are no more retries either.
const EXPORT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a span waits for others to be sent with it.
const EXPORT_INTERVAL: Duration = Duration::from_secs(5);
/// How often metrics are sent. OpenTelemetry's default.
const METRIC_INTERVAL: Duration = Duration::from_secs(60);
/// The bucket boundaries that OpenTelemetry recommends for the duration of requests, in seconds.
const DURATION_BOUNDARIES: [f64; 14] = [
    0.005, 0.01, 0.025, 0.05, 0.075, 0.1, 0.25, 0.5, 0.75, 1.0, 2.5, 5.0, 7.5, 10.0,
];
/// How many spans can wait. More are dropped.
const QUEUE_SIZE: usize = 2048;
/// The most spans in one export.
const BATCH_SIZE: usize = 512;
/// The most bytes read of a collector's response, which should be nearly empty.
const RESPONSE_LIMIT: usize = 64 * 1024;
/// What is logged for a response that is not OTLP, such as a web page.
const UNREADABLE: &str = "the collector's response could not be read";
/// The most bytes of a text that the client chose, such as the path. Bounds the memory of spans
/// that wait while the collector is down.
const TEXT_LIMIT: usize = 1024;

/// The running export of traces and metrics.
pub struct Telemetry {
    traces: SdkTracerProvider,
    /// Dropping the last handle sends what waits and blocks for up to 5 seconds, which would
    /// delay an exit that does not flush. So only [`Telemetry::flush`] drops it.
    metrics: ManuallyDrop<SdkMeterProvider>,
    status: ExportStatus,
}

impl Telemetry {
    /// Exports to the collector at `endpoint`, which must be valid. Does not connect to it yet.
    ///
    /// The library reads `OTEL_*` variables for anything that is not set here, so set everything
    /// that it allows. [`ExportClient`] removes the headers that they add.
    pub fn start(endpoint: &str) -> Self {
        let status = ExportStatus::default();
        let last_failure = LastFailure::default();
        let exporter = SpanExporter::builder()
            .with_http()
            .with_http_client(ExportClient::new(last_failure.clone(), rejected_spans))
            .with_endpoint(traces_url(endpoint))
            .with_protocol(Protocol::HttpBinary)
            .with_timeout(EXPORT_TIMEOUT)
            .build()
            // Without the library's error, which contains the endpoint.
            .unwrap_or_else(|_| panic!("a valid endpoint should be enough for the exporter"));
        let exporter = Watched {
            exporter,
            status: status.clone(),
            last_failure,
        };
        let batches = BatchConfigBuilder::default()
            .with_max_queue_size(QUEUE_SIZE)
            .with_max_export_batch_size(BATCH_SIZE)
            .with_scheduled_delay(EXPORT_INTERVAL)
            .build();
        let resource = service();
        let traces = SdkTracerProvider::builder()
            .with_span_processor(
                BatchSpanProcessor::builder(exporter)
                    .with_batch_config(batches)
                    .build(),
            )
            .with_sampler(Sampler::ParentBased(Box::new(Sampler::AlwaysOn)))
            .with_span_limits(SpanLimits::default())
            .with_resource(resource.clone())
            .build();

        let last_failure = LastFailure::default();
        let exporter = MetricExporter::builder()
            .with_http()
            .with_http_client(ExportClient::new(
                last_failure.clone(),
                rejected_data_points,
            ))
            .with_endpoint(metrics_url(endpoint))
            .with_protocol(Protocol::HttpBinary)
            .with_timeout(EXPORT_TIMEOUT)
            // Totals since the start, so that a lost export loses no requests.
            .with_temporality(Temporality::Cumulative)
            .build()
            .unwrap_or_else(|_| panic!("a valid endpoint should be enough for the exporter"));
        let exporter = Watched {
            exporter,
            status: status.clone(),
            last_failure,
        };
        let reader = PeriodicReader::builder(exporter)
            .with_interval(METRIC_INTERVAL)
            .build();
        let metrics = SdkMeterProvider::builder()
            .with_reader(reader)
            .with_resource(resource)
            .build();
        Self {
            traces,
            metrics: ManuallyDrop::new(metrics),
            status,
        }
    }

    pub fn tracer(&self) -> SdkTracer {
        self.traces.tracer(env!("CARGO_PKG_NAME"))
    }

    pub fn metrics(&self) -> Metrics {
        Metrics::new(&*self.metrics)
    }

    /// Sends the spans and metrics that still wait, both at once, and stops. Gives up after
    /// `limit`. Logs one line if anything could not be sent.
    pub async fn flush(self, limit: Duration) {
        let Self {
            traces,
            metrics,
            status,
        } = self;
        let metrics = ManuallyDrop::into_inner(metrics);
        status.start_flush();
        let started = Instant::now();
        let traces = on_thread(move || traces.shutdown_with_timeout(limit));
        let metrics = on_thread(move || metrics.shutdown_with_timeout(limit));
        let both = async { [traces.await, metrics.await] };
        let results = tokio::time::timeout(limit, both).await;

        // An export's own failure says the most. The library does not return it for spans.
        let error = if let Some(failure) = status.flush_failure() {
            Some(failure.to_owned())
        } else if started.elapsed() >= limit {
            Some("ran out of time".to_owned())
        } else {
            results.ok().into_iter().flatten().find_map(|result| {
                match result {
                    Ok(result) => result.err().map(|error| error.to_string()),
                    // The thread panicked, which has its own line.
                    Err(error) => Some(error.to_string()),
                }
            })
        };
        if let Some(error) = error {
            tracing::warn!(error, "telemetry flush failed");
        }
    }
}

/// Runs `call`, which blocks, on a new thread. The result arrives when it returns.
///
/// Not `spawn_blocking`, because dropping a runtime waits for that, and a collector can stall for
/// longer than the shutdown allows.
fn on_thread<T: Send + 'static>(call: impl FnOnce() -> T + Send + 'static) -> oneshot::Receiver<T> {
    let (done, returned) = oneshot::channel();
    thread::spawn(move || {
        let _ = done.send(call());
    });
    returned
}

/// What requests and attempts to call an upstream are measured with.
#[derive(Clone)]
pub struct Metrics {
    requests: Histogram<f64>,
    attempts: Histogram<f64>,
}

impl Metrics {
    pub fn new(provider: &impl MeterProvider) -> Self {
        let meter = provider.meter(env!("CARGO_PKG_NAME"));
        let histogram = |name, description| {
            meter
                .f64_histogram(name)
                .with_unit("s")
                .with_description(description)
                .with_boundaries(DURATION_BOUNDARIES.to_vec())
                .build()
        };
        Self {
            requests: histogram(
                "http.server.request.duration",
                "Duration of HTTP server requests.",
            ),
            attempts: histogram(
                "http.client.request.duration",
                "Duration of HTTP client requests.",
            ),
        }
    }

    fn record_request(&self, duration: Duration, labels: &[KeyValue]) {
        // In the unit of the histogram.
        self.requests.record(duration.as_secs_f64(), labels);
    }

    /// Records one attempt to call an upstream.
    pub fn record_attempt(&self, duration: Duration, labels: &[KeyValue]) {
        self.attempts.record(duration.as_secs_f64(), labels);
    }
}

/// Where traces go, for the collector at `endpoint`.
fn traces_url(endpoint: &str) -> String {
    signal_url(endpoint, "traces")
}

/// Where metrics go, for the collector at `endpoint`.
pub fn metrics_url(endpoint: &str) -> String {
    signal_url(endpoint, "metrics")
}

fn signal_url(endpoint: &str, signal: &str) -> String {
    let endpoint = endpoint.strip_suffix('/').unwrap_or(endpoint);
    format!("{endpoint}/v1/{signal}")
}

/// The identity of this process.
fn service() -> Resource {
    // Not `Resource::builder`, which adds what `OTEL_*` variables say.
    Resource::builder_empty()
        .with_detector(Box::new(TelemetryResourceDetector))
        .with_attributes([
            KeyValue::new("service.name", env!("CARGO_PKG_NAME")),
            KeyValue::new("service.version", env!("CARGO_PKG_VERSION")),
            KeyValue::new("service.instance.id", Uuid::new_v4().to_string()),
        ])
        .build()
}

/// Sends exports from the library's own thread, which has no async runtime.
///
/// It has its own, so that it neither needs a free worker nor delays a shutdown. The library's
/// clients would panic without one, or follow proxy variables such as `HTTP_PROXY`.
#[derive(Debug)]
struct ExportClient {
    runtime: Runtime,
    client: Client<HttpConnector, Full<Bytes>>,
    /// Why the last request failed.
    last_failure: LastFailure,
    /// Reads what a response rejected.
    rejection: fn(&[u8]) -> Option<String>,
}

impl ExportClient {
    fn new(last_failure: LastFailure, rejection: fn(&[u8]) -> Option<String>) -> Self {
        let runtime = Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the runtime for exports should start");
        let client = Client::builder(TokioExecutor::new())
            // The runtime runs only during an export, so it would not notice that the collector
            // has closed an idle connection.
            .pool_max_idle_per_host(0)
            .build_http();
        Self {
            runtime,
            client,
            last_failure,
            rejection,
        }
    }
}

#[async_trait]
impl HttpClient for ExportClient {
    async fn send_bytes(
        &self,
        mut request: http::Request<Bytes>,
    ) -> Result<http::Response<Bytes>, HttpError> {
        // The library adds the headers in `OTEL_EXPORTER_OTLP_HEADERS`, which can replace its own.
        let headers = request.headers_mut();
        headers.clear();
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/x-protobuf"),
        );
        let exchange = async {
            let response = self.client.request(request.map(Full::new)).await?;
            let (parts, body) = response.into_parts();
            let body = Limited::new(body, RESPONSE_LIMIT).collect().await?;
            Ok(http::Response::from_parts(parts, body.to_bytes()))
        };
        self.last_failure.take();
        // Without the client's log lines, which would describe every export.
        let response = tracing::subscriber::with_default(NoSubscriber::new(), || {
            self.runtime
                .block_on(async { tokio::time::timeout(EXPORT_TIMEOUT, exchange).await })
        })
        .map_err(HttpError::from)
        .and_then(|response| response);
        let failure = match &response {
            Ok(response) if response.status().is_success() => (self.rejection)(response.body()),
            // The library's error has the status.
            Ok(_) => None,
            Err(error) => Some(error::chain(&**error)),
        };
        if let Some(failure) = failure {
            self.last_failure.set(failure);
        }
        response
    }
}

/// Why a successful response to an export of traces still means that it failed, if it does.
fn rejected_spans(body: &[u8]) -> Option<String> {
    let Ok(response) = ExportTraceServiceResponse::decode(body) else {
        return Some(UNREADABLE.to_owned());
    };
    rejection(response.partial_success?.rejected_spans, "spans")
}

/// The same as [`rejected_spans`], for metrics.
fn rejected_data_points(body: &[u8]) -> Option<String> {
    let Ok(response) = ExportMetricsServiceResponse::decode(body) else {
        return Some(UNREADABLE.to_owned());
    };
    rejection(
        response.partial_success?.rejected_data_points,
        "data points",
    )
}

/// Nothing rejected is a success, even with a warning in the message.
fn rejection(rejected: i64, items: &str) -> Option<String> {
    // Without the collector's message, which can quote what it rejected, such as `tracestate`.
    (rejected > 0).then(|| format!("the collector rejected {rejected} {items}"))
}

/// The least severe spans that are exported, whatever `LOG_LEVEL` is.
pub const SPAN_LEVEL: Level = Level::INFO;

/// Turns spans of [`SPAN_LEVEL`] and above into OpenTelemetry's.
pub fn layer<S>(tracer: SdkTracer) -> impl Layer<S> + Send + Sync
where
    S: Subscriber + for<'span> LookupSpan<'span> + Send + Sync,
{
    tracing_opentelemetry::layer()
        .with_tracer(tracer)
        // Only what the code that creates a span gives it.
        .with_location(false)
        .with_threads(false)
        .with_target(false)
        .with_tracked_inactivity(false)
        // Log events stay out, because their text can hold what must not leave the service.
        .with_filter(filter_fn(|metadata| {
            metadata.is_span() && *metadata.level() <= SPAN_LEVEL
        }))
}

/// The server span of a request and its measurement. Does nothing for a health check.
pub struct RequestTelemetry {
    /// Has the span, which records nothing if telemetry is off.
    context: Context,
    /// What to record the request with, and the labels that are known from the start. `None` if
    /// telemetry is off.
    measurement: Option<(Metrics, Vec<KeyValue>)>,
}

impl RequestTelemetry {
    /// `span` must be new, and every other span of the request must be inside it.
    pub fn start(
        span: &Span,
        request: &Request,
        ids: &RequestIds,
        metrics: Option<&Metrics>,
    ) -> Self {
        // The route's pattern, because the real path would give every order its own span name
        // and time series.
        let route = request.extensions().get::<MatchedPath>();
        let route = route.map(MatchedPath::as_str);
        if route.is_some_and(health::is_check) {
            // Also applies to every span inside it. Fails only if telemetry is off.
            let _ = span.set_parent(Context::new().with_telemetry_suppressed());
            return Self {
                context: span.context(),
                measurement: None,
            };
        }

        let method = known_method(request.method());
        // What the span and the metric share.
        let mut shared = vec![
            KeyValue::new("http.request.method", method.unwrap_or("_OTHER")),
            KeyValue::new("url.scheme", "http"),
        ];
        if let Some(route) = route {
            shared.push(KeyValue::new("http.route", route.to_owned()));
        }
        // Before anything reads the span's context, which fixes its parent.
        if let Some(caller) = caller_context(request.headers()) {
            // Fails only if telemetry is off.
            let _ = span.set_parent(caller);
        }
        let context = span.context();
        if context.span().is_recording() {
            let mut name = method.unwrap_or("HTTP").to_owned();
            if let Some(route) = route {
                name = format!("{name} {route}");
            }
            let mut attributes = shared.clone();
            attributes.extend([
                // Without the query string, which may hold secrets.
                KeyValue::new("url.path", cut_off(request.uri().path())),
                KeyValue::new("request_id", ids.request_id.clone()),
                KeyValue::new("correlation_id", ids.correlation_id.clone()),
            ]);
            if method.is_none() {
                let original = cut_off(request.method().as_str());
                attributes.push(KeyValue::new("http.request.method_original", original));
            }
            if let Some(version) = protocol_version(request.version()) {
                attributes.push(KeyValue::new("network.protocol.version", version));
            }
            context.span().update_name(name);
            context.span().set_attributes(attributes);
        }
        let measurement = metrics.map(|metrics| (metrics.clone(), shared));
        Self {
            context,
            measurement,
        }
    }

    /// The IDs for the log lines of the request. `None` if telemetry is off or for a health
    /// check. A request that is not sampled has them too.
    pub fn trace_ids(&self) -> Option<TraceIds> {
        let span = self.context.span();
        let span = span.span_context();
        span.is_valid().then(|| TraceIds {
            trace_id: span.trace_id().to_string(),
            span_id: span.span_id().to_string(),
        })
    }

    /// Records the request, and ends the span now, although tasks that the handler has started
    /// can still hold it.
    ///
    /// `status` is `None` if the request was cancelled before its response was ready.
    pub fn end(&mut self, status: Option<StatusCode>, duration: Duration) {
        let span = self.context.span();
        let error = match status {
            None => Some("cancelled".to_owned()),
            Some(status) if status.is_server_error() => Some(status.as_str().to_owned()),
            Some(_) => None,
        };
        if error.is_some() {
            // Without a description, because the text of an error may hold secrets.
            span.set_status(Status::error(""));
        }
        let status = status.map(|status| i64::from(status.as_u16()));
        let outcome: Vec<_> = [
            status.map(|status| KeyValue::new("http.response.status_code", status)),
            error.map(|error| KeyValue::new("error.type", error)),
        ]
        .into_iter()
        .flatten()
        .collect();
        for attribute in &outcome {
            span.set_attribute(attribute.clone());
        }
        span.end();
        if let Some((metrics, mut labels)) = self.measurement.take() {
            labels.extend(outcome);
            metrics.record_request(duration, &labels);
        }
    }
}

/// The trace that the caller's `traceparent` and `tracestate` headers continue, as W3C Trace
/// Context defines them. `None` starts a new trace. `baggage` is ignored.
fn caller_context(headers: &HeaderMap) -> Option<Context> {
    let parent = single_value(headers, "traceparent")?.to_str().ok()?;
    if !is_well_formed(parent) {
        return None;
    }
    let mut carrier = HashMap::from([("traceparent".to_owned(), parent.to_owned())]);
    // Several `tracestate` headers are one list. All or nothing, so that no part of it is lost
    // unnoticed.
    let state: Result<Vec<_>, _> = headers
        .get_all("tracestate")
        .iter()
        .map(HeaderValue::to_str)
        .collect();
    // One member at a time, because the library rejects the whole list for one that it cannot
    // read, including some that W3C allows.
    let state = state
        .unwrap_or_default()
        .iter()
        .flat_map(|header| header.split(','))
        .filter(|member| TraceState::from_str(member).is_ok())
        .collect::<Vec<_>>()
        .join(",");
    // Kept with each waiting span, so bounded like the other text of a client.
    if state.len() <= TEXT_LIMIT {
        carrier.insert("tracestate".to_owned(), state);
    }
    let context = TraceContextPropagator::new().extract_with_context(&Context::new(), &carrier);
    let valid = context.span().span_context().is_valid();
    valid.then_some(context)
}

/// Whether the version, trace ID, parent ID and flags of a `traceparent` are lower-case hex
/// digits of the right number, with nothing after them in version 00. The library does not check
/// all of this: it reads shorter IDs, a `+`, an upper-case version and a trailing `-`.
fn is_well_formed(traceparent: &str) -> bool {
    let mut parts = traceparent.split('-');
    let fields = [2, 32, 16, 2].into_iter().all(|length| {
        parts.next().is_some_and(|part| {
            part.len() == length && part.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
    });
    // Later versions may add fields.
    fields && (!traceparent.starts_with("00-") || parts.next().is_none())
}

/// The method, if OpenTelemetry knows it. Others are only what a client made up.
pub fn known_method(method: &Method) -> Option<&'static str> {
    const KNOWN: [&str; 10] = [
        "CONNECT", "DELETE", "GET", "HEAD", "OPTIONS", "PATCH", "POST", "PUT", "QUERY", "TRACE",
    ];
    KNOWN.into_iter().find(|known| method == known)
}

pub fn cut_off(text: &str) -> String {
    text[..text.floor_char_boundary(TEXT_LIMIT)].to_owned()
}

pub fn protocol_version(version: Version) -> Option<&'static str> {
    match version {
        Version::HTTP_10 => Some("1.0"),
        Version::HTTP_11 => Some("1.1"),
        _ => None,
    }
}
