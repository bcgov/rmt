use std::{
    io, mem,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc},
    thread,
    time::Duration,
};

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

/// The most bytes of log lines that can wait to be written. Further lines are dropped.
///
/// Counted in bytes, because a line with the text of an error can have any length. 4 MiB holds
/// over 10,000 request lines, which rides out a short pause of whatever reads stdout, and is
/// little next to the memory that a container usually has.
pub const QUEUE_LIMIT: usize = 4 * 1024 * 1024;

/// How long an exit that is not a shutdown, such as a failed start, waits for its log lines. A
/// stdout that is read takes them far sooner.
const EXIT_FLUSH_LIMIT: Duration = Duration::from_secs(1);

/// Writes log lines from a thread of its own, so that the thread that logs them never waits.
///
/// Writing to stdout blocks while nobody reads it, for example when a log collector stalls. Up to
/// [`QUEUE_LIMIT`] bytes of lines then wait. A line that does not fit is dropped, and so is every
/// line after it until those that wait are written. A `log lines dropped` line then has their
/// number.
#[derive(Clone, Default)]
pub struct BackgroundWriter(Arc<Queue>);

/// What the threads that log share with the thread that writes.
#[derive(Default)]
struct Queue {
    waiting: Mutex<Waiting>,
    /// Signalled when there may be something to write.
    changed: Condvar,
}

/// Tells whoever waits for the lines that they are written.
type Done = Box<dyn FnOnce() + Send>;

#[derive(Default)]
struct Waiting {
    /// Whole lines, in the order that they were logged.
    lines: Vec<u8>,
    /// The bytes that are being written, which still count towards [`QUEUE_LIMIT`].
    writing: usize,
    /// The lines dropped since the last report.
    dropped: u64,
    /// Each is called once every line logged before it has been written.
    flushes: Vec<Done>,
}

impl BackgroundWriter {
    /// Starts the thread that writes to `output`. Its own line about dropped lines follows
    /// `level`, like any other.
    pub fn start(output: impl io::Write + Send + 'static, level: Level) -> Self {
        let writer = Self::default();
        let queue = writer.clone();
        thread::spawn(move || queue.write_to(output, level));
        writer
    }

    /// Waits until every line so far has been written. Can wait forever, so limit it.
    pub async fn flush(&self) {
        let (done, flushed) = oneshot::channel();
        self.after_written(move || {
            let _ = done.send(());
        });
        let _ = flushed.await;
    }

    /// Like [`flush`](Self::flush), for an exit that is not a shutdown. Blocks the thread, for at
    /// most [`EXIT_FLUSH_LIMIT`].
    pub fn flush_before_exit(&self) {
        let (done, flushed) = mpsc::channel();
        self.after_written(move || {
            let _ = done.send(());
        });
        // An error means that stdout is blocked. The process exits anyway.
        let _ = flushed.recv_timeout(EXIT_FLUSH_LIMIT);
    }

    fn after_written(&self, done: impl FnOnce() + Send + 'static) {
        self.waiting().flushes.push(Box::new(done));
        self.0.changed.notify_one();
    }

    fn write_to(&self, mut output: impl io::Write, level: Level) {
        // Holds the line about dropped lines until it is written. No thread writes this queue and
        // nothing else is in it, so the limit cannot drop that line and its count.
        let own = Self::default();
        tracing::subscriber::with_default(subscriber(level, own.clone(), None), || {
            loop {
                let (lines, flushes) = self.take();
                // There is nowhere to report that a log line was not written.
                let _ = output.write_all(&lines);
                if let Some(count) = self.written() {
                    tracing::warn!(count, "log lines dropped");
                    let report = mem::take(&mut own.waiting().lines);
                    let _ = output.write_all(&report);
                }
                if !flushes.is_empty() {
                    let _ = output.flush();
                    for done in flushes {
                        done();
                    }
                }
            }
        });
    }

    /// Waits until there is something to do, and takes it.
    fn take(&self) -> (Vec<u8>, Vec<Done>) {
        let mut waiting = self
            .0
            .changed
            .wait_while(self.waiting(), |waiting| {
                waiting.lines.is_empty() && waiting.dropped == 0 && waiting.flushes.is_empty()
            })
            .unwrap_or_else(PoisonError::into_inner);
        waiting.writing = waiting.lines.len();
        (
            mem::take(&mut waiting.lines),
            mem::take(&mut waiting.flushes),
        )
    }

    /// Frees the space of what [`take`](Self::take) returned. Returns the number of dropped
    /// lines once every line that was kept before them has been written.
    fn written(&self) -> Option<u64> {
        let mut waiting = self.waiting();
        waiting.writing = 0;
        (waiting.lines.is_empty() && waiting.dropped > 0).then(|| mem::take(&mut waiting.dropped))
    }

    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.0
            .waiting
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl io::Write for BackgroundWriter {
    /// Takes one whole line, which is how the log layer writes. Never blocks on the output.
    fn write(&mut self, line: &[u8]) -> io::Result<usize> {
        let mut waiting = self.waiting();
        // Also drops a line that would fit, if an earlier one did not: the lines that are kept are
        // then the first ones, and one report counts all the others.
        if waiting.dropped > 0 || waiting.writing + waiting.lines.len() + line.len() > QUEUE_LIMIT {
            waiting.dropped += 1;
        } else {
            waiting.lines.extend_from_slice(line);
        }
        drop(waiting);
        self.0.changed.notify_one();
        Ok(line.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl<'writer> MakeWriter<'writer> for BackgroundWriter {
    type Writer = Self;

    fn make_writer(&'writer self) -> Self {
        self.clone()
    }
}

/// Writes the lines that wait before a panic ends the process. Hold it in `main`.
pub struct FlushOnPanic(pub BackgroundWriter);

impl Drop for FlushOnPanic {
    fn drop(&mut self) {
        // Not on every drop: after a shutdown, waiting again could delay the exit.
        if thread::panicking() {
            self.0.flush_before_exit();
        }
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

#[cfg(test)]
mod tests {
    use std::{io::Write as _, sync::mpsc};

    use serde_json::Value;

    use super::*;
    use crate::log_lines::log_lines;

    /// An output that takes nothing until it is opened, like a stdout that is not read.
    struct Gate {
        opened: mpsc::Receiver<()>,
        written: Arc<Mutex<Vec<u8>>>,
    }

    impl io::Write for Gate {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            // An error means that the sender is gone, which leaves the gate open.
            let _ = self.opened.recv();
            self.written.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Writes `lines` while the output takes nothing, then lets it take everything. Returns
    /// what arrives.
    fn write_while_stalled(lines: &[String], level: Level) -> Vec<u8> {
        let (open, opened) = mpsc::channel();
        let written = Arc::default();
        let gate = Gate {
            opened,
            written: Arc::clone(&written),
        };
        let mut writer = BackgroundWriter::start(gate, level);
        for line in lines {
            writer.write_all(line.as_bytes()).unwrap();
        }
        drop(open);
        writer.flush_before_exit();
        mem::take(&mut *written.lock().unwrap())
    }

    /// A line of `length` bytes, which starts with its number.
    fn line(number: usize, length: usize) -> String {
        let start = format!(r#"{{"number":{number},"padding":""#);
        let padding = "x".repeat(length - start.len() - "\"}\n".len());
        format!("{start}{padding}\"}}\n")
    }

    /// Splits what arrived into the numbered lines and the line about the others.
    fn kept_and_report(written: &[u8]) -> (&str, Value) {
        let written = std::str::from_utf8(written).unwrap();
        let report = written.trim_end().rfind('\n').unwrap() + 1;
        let (kept, report) = written.split_at(report);
        (kept, log_lines(report.as_bytes()).remove(0))
    }

    #[test]
    fn the_lines_that_wait_never_exceed_the_limit_in_bytes() {
        // Short and long lines, and then more short ones that would still fit.
        for length in [100, 100 * 1024] {
            let mut lines: Vec<_> = (0..2 * QUEUE_LIMIT / length)
                .map(|number| line(number, length))
                .collect();
            lines.push(line(lines.len(), 100));

            let written = write_while_stalled(&lines, Level::INFO);

            let (kept, report) = kept_and_report(&written);
            assert!(kept.len() <= QUEUE_LIMIT, "{}", kept.len());
            // The limit counts bytes, so however long the lines are, it is nearly reached.
            assert!(kept.len() > QUEUE_LIMIT - length, "{}", kept.len());
            // The first lines, in order.
            let count = kept.lines().count();
            assert_eq!(kept, lines[..count].concat());
            assert_eq!(report["message"], "log lines dropped");
            assert_eq!(report["level"], "WARN");
            assert_eq!(report["count"], lines.len() - count);
        }
    }

    #[test]
    fn a_line_that_is_longer_than_the_limit_is_dropped_and_counted() {
        let written = write_while_stalled(&[line(0, QUEUE_LIMIT + 1)], Level::INFO);

        let report = log_lines(&written);
        assert_eq!(report.len(), 1, "{report:?}");
        assert_eq!(report[0]["count"], 1);
    }

    #[test]
    fn the_log_level_hides_the_line_about_dropped_lines() {
        let written = write_while_stalled(&[line(0, QUEUE_LIMIT + 1)], Level::ERROR);

        assert_eq!(String::from_utf8_lossy(&written), "");
    }
}
