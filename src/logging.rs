mod background_writer;

use opentelemetry_sdk::trace::SdkTracer;
use tracing::{Level, Span, Subscriber};
use tracing_subscriber::{
    Registry,
    filter::filter_fn,
    fmt::MakeWriter,
    layer::SubscriberExt,
    registry::{LookupSpan, SpanRef},
    util::SubscriberInitExt,
};

use crate::telemetry;

pub use background_writer::{BackgroundWriter, FlushOnPanic};

/// The IDs on every line written during a request. See `GLOSSARY.md`.
#[derive(Clone)]
pub struct RequestIds {
    pub request_id: String,
    pub correlation_id: String,
}

/// The IDs on every line written during a traced request. See "Trace ID" in `GLOSSARY.md`.
#[derive(Clone)]
pub struct TraceIds {
    /// In lower-case hex, as is `span_id`.
    pub trace_id: String,
    /// The request's server span, not a span inside it.
    pub span_id: String,
}

/// The targets of the OpenTelemetry library's own log lines, which would repeat for every failed
/// export. It writes them only if some dependency turns on its `internal-logs` feature.
const LIBRARY_TARGETS: [&str; 4] = [
    "opentelemetry",
    "opentelemetry-http",
    "opentelemetry-otlp",
    "opentelemetry_sdk",
];

/// The target of Axum's lines about a request that an extractor rejected. They are at `TRACE` and
/// quote what was rejected, such as a segment of the path, so they are hidden at every level.
const REJECTION_TARGET: &str = "axum::rejection";

/// Logs everything up to `level`, from the service and its libraries, as flat JSON to `writer`.
/// Gives spans to `tracer`, if there is one.
///
/// Also installs [`report_panics`]. Call once, at startup.
pub fn init(level: Level, writer: BackgroundWriter, tracer: Option<SdkTracer>) {
    subscriber(level, writer, tracer).init();
    report_panics();
}

/// Logs what `start` does, although [`init`] has not been called yet. Reports its panics too.
pub fn while_starting<T>(level: Level, writer: BackgroundWriter, start: impl FnOnce() -> T) -> T {
    report_panics();
    tracing::subscriber::with_default(subscriber(level, writer, None), start)
}

/// Logs every panic in the process as one line, instead of Rust's plain text on stderr.
///
/// During a request the line has its IDs, because the panicking code runs inside its span.
pub fn report_panics() {
    std::panic::set_hook(Box::new(|panic| {
        let error = panic.payload_as_str().unwrap_or("unknown panic");
        let location = panic.location().map(ToString::to_string);
        tracing::error!(error, location, "panic");
    }));
}

/// The same logs as [`init`], written to `writer`.
pub fn subscriber<W>(
    level: Level,
    writer: W,
    tracer: Option<SdkTracer>,
) -> impl Subscriber + Send + Sync
where
    W: for<'writer> MakeWriter<'writer> + Send + Sync + 'static,
{
    let mut json = json_subscriber::layer()
        .with_writer(writer)
        .flatten_event(true)
        .with_current_span(false)
        .with_span_list(false)
        .with_target(false);
    let fields = json.inner_layer_mut();
    // The names are part of the contract: see ADR 0008.
    fields.add_static_field("service_name", env!("CARGO_PKG_NAME").into());
    fields.add_static_field("service_version", env!("CARGO_PKG_VERSION").into());
    // The module that wrote the line, which `tracing` calls its target.
    fields.with_target("logger");
    fields.add_from_span("request_id", |span| {
        kept(span, |ids: &RequestIds| ids.request_id.clone())
    });
    fields.add_from_span("correlation_id", |span| {
        kept(span, |ids: &RequestIds| ids.correlation_id.clone())
    });
    fields.add_from_span("trace_id", |span| {
        kept(span, |ids: &TraceIds| ids.trace_id.clone())
    });
    fields.add_from_span("span_id", |span| {
        kept(span, |ids: &TraceIds| ids.span_id.clone())
    });

    // With a tracer, exactly the exported spans, whatever `level` is. Less severe ones must stay
    // disabled: a task that continued one would lose its request's trace, because that span is
    // not part of it. Lines inside them still have the IDs, from the request's span.
    let span_level = match tracer {
        Some(_) => telemetry::SPAN_LEVEL,
        None => level,
    };
    let enabled = filter_fn(move |metadata| {
        let least_severe = if metadata.is_span() {
            span_level
        } else {
            level
        };
        // Not by prefix, which an application's own target can share.
        let target = metadata.target();
        let hidden = metadata.is_event()
            && (LIBRARY_TARGETS.contains(&target) || target == REJECTION_TARGET);
        !hidden && *metadata.level() <= least_severe
    })
    .with_max_level_hint(level.max(span_level));

    tracing_subscriber::registry()
        .with(tracer.map(telemetry::layer))
        .with(enabled)
        .with(json)
}

/// A span that adds `ids` to every line written inside it, at any depth.
///
/// The IDs are not span fields, because flattening those also adds the span's name to every
/// line and lets a nested span replace the IDs.
pub fn request_span(ids: RequestIds) -> Span {
    // At any other level, a less verbose `LOG_LEVEL` would disable the span and lose the IDs.
    let span = tracing::error_span!("request", otel.kind = "server");
    keep_in(&span, ids);
    span
}

/// Adds `ids` to every line written inside `span`, which [`request_span`] has made.
pub fn add_trace_ids(span: &Span, ids: TraceIds) {
    keep_in(span, ids);
}

/// The correlation ID of the request whose span this code is inside, if any.
pub fn current_correlation_id() -> Option<String> {
    Span::current()
        .with_subscriber(|(id, dispatch)| {
            let span = dispatch.downcast_ref::<Registry>()?.span(id)?;
            kept(&span, |ids: &RequestIds| ids.correlation_id.clone())
        })
        .flatten()
}

/// Stores `value` in `span`, for [`kept`] to find from any span inside it.
fn keep_in<T: Send + Sync + 'static>(span: &Span, value: T) {
    span.with_subscriber(|(id, dispatch)| {
        if let Some(span) = dispatch
            .downcast_ref::<Registry>()
            .and_then(|registry| registry.span(id))
        {
            span.extensions_mut().insert(value);
        }
    });
}

/// Reads with `read` what [`keep_in`] stored in `span` or a span around it.
fn kept<T, S>(span: &SpanRef<'_, S>, read: impl Fn(&T) -> String) -> Option<String>
where
    T: 'static,
    S: for<'a> LookupSpan<'a>,
{
    span.scope()
        .find_map(|span| span.extensions().get::<T>().map(&read))
}
