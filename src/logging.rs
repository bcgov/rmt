use std::{io, sync::mpsc, thread};

use opentelemetry_sdk::trace::SdkTracer;
use tokio::sync::oneshot;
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

/// Logs everything up to `level`, from the service and its libraries, as flat JSON on stdout.
/// Gives spans to `tracer`, if there is one.
///
/// Also installs [`report_panics`]. Call once, at startup.
pub fn init(level: Level, tracer: Option<SdkTracer>) {
    subscriber(level, std::io::stdout, tracer).init();
    report_panics();
}

/// Logs what `start` does, although [`init`] has not been called yet. Reports its panics too.
pub fn while_starting<T>(level: Level, start: impl FnOnce() -> T) -> T {
    report_panics();
    tracing::subscriber::with_default(subscriber(level, std::io::stdout, None), start)
}

/// Writes log lines from a thread of its own, so that the thread that logs them never waits.
///
/// Writing to stdout blocks while nobody reads it, for example when a log collector stalls.
#[derive(Clone)]
pub struct BackgroundWriter(mpsc::Sender<Message>);

enum Message {
    Write(Vec<u8>),
    /// Answered once everything sent before it has been written.
    Flush(oneshot::Sender<()>),
}

impl BackgroundWriter {
    pub fn start(mut output: impl io::Write + Send + 'static) -> Self {
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            for message in receiver {
                match message {
                    // There is nowhere to report that a log line was not written.
                    Message::Write(line) => drop(output.write_all(&line)),
                    Message::Flush(done) => {
                        let _ = output.flush();
                        let _ = done.send(());
                    }
                }
            }
        });
        Self(sender)
    }

    /// Waits until every line so far has been written. Can wait forever, so limit it.
    pub async fn flush(&self) {
        let (done, flushed) = oneshot::channel();
        let _ = self.0.send(Message::Flush(done));
        let _ = flushed.await;
    }
}

impl io::Write for BackgroundWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let _ = self.0.send(Message::Write(bytes.to_vec()));
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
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
        .with_span_list(false);
    let fields = json.inner_layer_mut();
    fields.add_static_field("service", env!("CARGO_PKG_NAME").into());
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
        let from_library = metadata.is_event() && LIBRARY_TARGETS.contains(&metadata.target());
        !from_library && *metadata.level() <= least_severe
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
