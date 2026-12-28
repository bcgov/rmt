use std::{
    io, mem,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc},
    thread,
    time::Duration,
};

use tokio::sync::oneshot;
use tracing::Level;
use tracing_subscriber::fmt::MakeWriter;

use super::subscriber;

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
#[derive(Clone)]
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
        let writer = Self::unwritten();
        let queue = writer.clone();
        thread::spawn(move || queue.write_to(output, level));
        writer
    }

    /// A queue that no thread writes, so its lines stay until they are taken.
    fn unwritten() -> Self {
        Self(Arc::default())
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
        // Holds the line about dropped lines until it is written. Nothing else is in it, so the
        // limit cannot drop that line and its count.
        let report = Self::unwritten();
        tracing::subscriber::with_default(subscriber(level, report.clone(), None), || {
            loop {
                let (lines, flushes) = self.take();
                // There is nowhere to report that a log line was not written.
                let _ = output.write_all(&lines);
                if let Some(count) = self.written() {
                    tracing::warn!(count, "log lines dropped");
                    let line = mem::take(&mut report.waiting().lines);
                    let _ = output.write_all(&line);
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

#[cfg(test)]
mod tests {
    use std::{io::Write as _, sync::mpsc};

    use serde_json::Value;

    use super::*;
    use crate::log_lines::log_lines;

    /// An output that takes nothing until it is opened, like a stdout that is not read.
    struct Gate {
        /// Told of every write, before it waits.
        entered: mpsc::Sender<()>,
        opened: mpsc::Receiver<()>,
        written: Arc<Mutex<Vec<u8>>>,
    }

    impl io::Write for Gate {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let _ = self.entered.send(());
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
        let (entered, writing) = mpsc::channel();
        let (open, opened) = mpsc::channel();
        let written = Arc::default();
        let gate = Gate {
            entered,
            opened,
            written: Arc::clone(&written),
        };
        let mut writer = BackgroundWriter::start(gate, level);
        for (number, line) in lines.iter().enumerate() {
            writer.write_all(line.as_bytes()).unwrap();
            // So that the first line is being written, not waiting, when the others arrive. A
            // line that does not fit is never written.
            if number == 0 && line.len() <= QUEUE_LIMIT {
                writing.recv_timeout(Duration::from_secs(5)).unwrap();
            }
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
