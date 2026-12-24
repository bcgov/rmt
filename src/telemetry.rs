//! Traces, pushed to an OpenTelemetry collector over OTLP: see ADR 0004.
//!
//! Handlers need nothing from here: spans that they create with `tracing` are exported too.

use std::{thread, time::Duration};

use async_trait::async_trait;
use axum::{
    body::Bytes,
    extract::{MatchedPath, Request},
    http::{self, HeaderValue, Method, StatusCode, Version, header},
};
use http_body_util::{BodyExt, Full, Limited};
use hyper_util::{
    client::legacy::{Client, connect::HttpConnector},
    rt::TokioExecutor,
};
use opentelemetry::{
    Context, KeyValue,
    trace::{Status, TraceContextExt, TracerProvider},
};
use opentelemetry_http::{HttpClient, HttpError};
use opentelemetry_otlp::{Protocol, SpanExporter, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::{
    Resource,
    resource::TelemetryResourceDetector,
    trace::{
        BatchConfigBuilder, BatchSpanProcessor, Sampler, SdkTracer, SdkTracerProvider, SpanLimits,
    },
};
use tokio::{
    runtime::{Builder, Runtime},
    sync::oneshot,
};
use tracing::{Level, Span, Subscriber, subscriber::NoSubscriber};
use tracing_opentelemetry::OpenTelemetrySpanExt;
use tracing_subscriber::{Layer, filter::filter_fn, registry::LookupSpan};
use uuid::Uuid;

use crate::{health, logging::RequestIds};

/// The longest that a shutdown waits for the collector.
pub const FLUSH_LIMIT: Duration = Duration::from_secs(5);

/// How long one attempt to export can take. After this long, there are no more retries either.
const EXPORT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a span waits for others to be sent with it.
const EXPORT_INTERVAL: Duration = Duration::from_secs(5);
/// How many spans can wait. More are dropped.
const QUEUE_SIZE: usize = 2048;
/// The most spans in one export.
const BATCH_SIZE: usize = 512;
/// The most bytes read of a collector's response, which should be nearly empty.
const RESPONSE_LIMIT: usize = 64 * 1024;
/// The most bytes of a text that the client chose, such as the path. Bounds the memory of spans
/// that wait while the collector is down.
const TEXT_LIMIT: usize = 1024;

/// The running export of traces.
pub struct Telemetry {
    provider: SdkTracerProvider,
}

impl Telemetry {
    /// Exports to the collector at `endpoint`, which must be valid. Does not connect to it yet.
    ///
    /// The library reads `OTEL_*` variables for anything that is not set here, so set everything
    /// that it allows. [`ExportClient`] removes the headers that they add.
    pub fn start(endpoint: &str) -> Self {
        let exporter = SpanExporter::builder()
            .with_http()
            .with_http_client(ExportClient::new())
            .with_endpoint(traces_url(endpoint))
            .with_protocol(Protocol::HttpBinary)
            .with_timeout(EXPORT_TIMEOUT)
            .build()
            // Without the library's error, which contains the endpoint.
            .unwrap_or_else(|_| panic!("a valid endpoint should be enough for the exporter"));
        let batches = BatchConfigBuilder::default()
            .with_max_queue_size(QUEUE_SIZE)
            .with_max_export_batch_size(BATCH_SIZE)
            .with_scheduled_delay(EXPORT_INTERVAL)
            .build();
        let provider = SdkTracerProvider::builder()
            .with_span_processor(
                BatchSpanProcessor::builder(exporter)
                    .with_batch_config(batches)
                    .build(),
            )
            .with_sampler(Sampler::ParentBased(Box::new(Sampler::AlwaysOn)))
            .with_span_limits(SpanLimits::default())
            .with_resource(service())
            .build();
        Self { provider }
    }

    pub fn tracer(&self) -> SdkTracer {
        self.provider.tracer(env!("CARGO_PKG_NAME"))
    }

    /// Sends the spans that still wait, and stops. Gives up after `limit`.
    pub async fn flush(self, limit: Duration) {
        let (done, flushed) = oneshot::channel();
        // The library blocks its caller. Not `spawn_blocking`, because dropping a runtime waits
        // for that, and a collector can stall for longer than the limit.
        thread::spawn(move || {
            let _ = self.provider.shutdown_with_timeout(limit);
            let _ = done.send(());
        });
        let _ = tokio::time::timeout(limit, flushed).await;
    }
}

/// Where traces go, for the collector at `endpoint`.
pub fn traces_url(endpoint: &str) -> String {
    let endpoint = endpoint.strip_suffix('/').unwrap_or(endpoint);
    format!("{endpoint}/v1/traces")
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
}

impl ExportClient {
    fn new() -> Self {
        let runtime = Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("the runtime for exports should start");
        let client = Client::builder(TokioExecutor::new())
            // The runtime runs only during an export, so it would not notice that the collector
            // has closed an idle connection.
            .pool_max_idle_per_host(0)
            .build_http();
        Self { runtime, client }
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
        // Without the client's log lines, which would describe every export.
        tracing::subscriber::with_default(NoSubscriber::new(), || {
            self.runtime
                .block_on(async { tokio::time::timeout(EXPORT_TIMEOUT, exchange).await })
        })?
    }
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

/// The server span of a request. Does nothing if telemetry is off or for a health check.
pub struct RequestTrace(Context);

impl RequestTrace {
    /// `span` must be new, and every other span of the request must be inside it.
    pub fn start(span: &Span, request: &Request, ids: &RequestIds) -> Self {
        // The route's pattern, because the real path would give every order its own span name.
        let route = request.extensions().get::<MatchedPath>();
        let route = route.map(MatchedPath::as_str);
        if route.is_some_and(health::is_check) {
            // Also applies to every span inside it. Fails only if telemetry is off.
            let _ = span.set_parent(Context::new().with_telemetry_suppressed());
        }
        let context = span.context();
        if !context.span().is_recording() {
            return Self(context);
        }

        let method = known_method(request.method());
        let mut name = method.unwrap_or("HTTP").to_owned();
        let mut attributes = vec![
            KeyValue::new("http.request.method", method.unwrap_or("_OTHER")),
            KeyValue::new("url.scheme", "http"),
            // Without the query string, which may hold secrets.
            KeyValue::new("url.path", cut_off(request.uri().path())),
            KeyValue::new("request_id", ids.request_id.clone()),
            KeyValue::new("correlation_id", ids.correlation_id.clone()),
        ];
        if let Some(route) = route {
            name = format!("{name} {route}");
            attributes.push(KeyValue::new("http.route", route.to_owned()));
        }
        if method.is_none() {
            let original = cut_off(request.method().as_str());
            attributes.push(KeyValue::new("http.request.method_original", original));
        }
        if let Some(version) = protocol_version(request.version()) {
            attributes.push(KeyValue::new("network.protocol.version", version));
        }
        context.span().update_name(name);
        context.span().set_attributes(attributes);
        Self(context)
    }

    /// Ends the span now, although tasks that the handler has started can still hold it.
    ///
    /// `status` is `None` if the request was cancelled before its response was ready.
    pub fn end(&self, status: Option<StatusCode>) {
        let span = self.0.span();
        let error = match status {
            None => Some("cancelled".to_owned()),
            Some(status) if status.is_server_error() => Some(status.as_str().to_owned()),
            Some(_) => None,
        };
        if let Some(status) = status {
            let status = i64::from(status.as_u16());
            span.set_attribute(KeyValue::new("http.response.status_code", status));
        }
        if let Some(error) = error {
            span.set_attribute(KeyValue::new("error.type", error));
            // Without a description, because the text of an error may hold secrets.
            span.set_status(Status::error(""));
        }
        span.end();
    }
}

/// The method, if OpenTelemetry knows it. Others are only what a client made up.
fn known_method(method: &Method) -> Option<&'static str> {
    const KNOWN: [&str; 10] = [
        "CONNECT", "DELETE", "GET", "HEAD", "OPTIONS", "PATCH", "POST", "PUT", "QUERY", "TRACE",
    ];
    KNOWN.into_iter().find(|known| method == known)
}

fn cut_off(text: &str) -> String {
    text[..text.floor_char_boundary(TEXT_LIMIT)].to_owned()
}

fn protocol_version(version: Version) -> Option<&'static str> {
    match version {
        Version::HTTP_10 => Some("1.0"),
        Version::HTTP_11 => Some("1.1"),
        _ => None,
    }
}
