use std::{
    io,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use tokio::{
    net::TcpListener,
    signal::unix::{Signal, SignalKind, signal},
    time::Instant,
};

use crate::{logging::BackgroundWriter, server::Server};

/// A signal that stops the service.
#[derive(Clone, Copy)]
pub enum StopSignal {
    Terminate,
    Interrupt,
}

impl StopSignal {
    fn name(self) -> &'static str {
        match self {
            Self::Terminate => "SIGTERM",
            Self::Interrupt => "SIGINT",
        }
    }
}

/// Receives every [`StopSignal`] sent to the process.
pub struct Signals {
    terminate: Signal,
    interrupt: Signal,
}

impl Signals {
    /// From now on, these signals no longer end the process. Call inside a runtime.
    pub fn listen() -> io::Result<Self> {
        Ok(Self {
            terminate: signal(SignalKind::terminate())?,
            interrupt: signal(SignalKind::interrupt())?,
        })
    }

    pub async fn next(&mut self) -> StopSignal {
        tokio::select! {
            _ = self.terminate.recv() => StopSignal::Terminate,
            _ = self.interrupt.recv() => StopSignal::Interrupt,
        }
    }
}

/// Whether the service has been told to stop. Clones share the answer.
#[derive(Clone, Default)]
pub struct Stopping(Arc<AtomicBool>);

impl Stopping {
    pub fn start(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn has_started(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// The shutdown delay and the shutdown timeout. See `GLOSSARY.md`.
#[derive(Clone, Copy)]
pub struct ShutdownTimes {
    pub delay: Duration,
    /// Starts when the delay ends.
    pub timeout: Duration,
}

/// How long the process can stay after the shutdown timeout or a second signal, to log the last
/// lines. Fixed, however many requests are being cut off.
const CLEANUP_LIMIT: Duration = Duration::from_millis(20);

/// Serves connections from `listener` until a signal arrives, then for the shutdown delay, and
/// stops. Returns the exit code of the service: a failure if requests may have been cut off, by the
/// timeout or by a second signal.
///
/// Starts `stopping`, which the router of `server` must share, when the signal arrives.
///
/// Once every request has finished, runs `flush` with the time that it can take, to send what the
/// requests have left behind. It must not block.
///
/// Run it on a runtime that no handler uses, on a thread whose log lines go through `logs`.
/// Otherwise blocking code or a stalled stdout can delay it.
pub async fn serve_until_stopped(
    server: Server,
    mut listener: TcpListener,
    stopping: Stopping,
    times: ShutdownTimes,
    logs: BackgroundWriter,
    flush: impl AsyncFnOnce(Duration),
    mut next_signal: impl AsyncFnMut() -> StopSignal,
) -> ExitCode {
    let signal = tokio::select! {
        biased;
        signal = next_signal() => signal,
        never = server.accept(&mut listener) => never,
    };
    stopping.start();
    tracing::info!(signal = signal.name(), "shutting down");

    // Without a delay, not even one more connection is accepted.
    let second_signal = if times.delay.is_zero() {
        None
    } else {
        tokio::select! {
            biased;
            signal = next_signal() => Some(signal),
            () = tokio::time::sleep(times.delay) => None,
            never = server.accept(&mut listener) => never,
        }
    };
    drop(listener);
    if let Some(signal) = second_signal {
        return interrupt(signal, &server, &logs).await;
    }
    server.finish();

    let deadline = Instant::now() + times.timeout;
    tokio::select! {
        biased;
        () = server.closed() => {
            tokio::select! {
                biased;
                () = flush(deadline.saturating_duration_since(Instant::now())) => {}
                signal = next_signal() => return interrupt(signal, &server, &logs).await,
            }
            tracing::info!("stopped");
            tokio::select! {
                biased;
                // An error means that stdout is blocked. The process exits anyway.
                _ = tokio::time::timeout_at(deadline + CLEANUP_LIMIT, logs.flush()) => {
                    ExitCode::SUCCESS
                }
                _ = next_signal() => ExitCode::FAILURE,
            }
        }
        signal = next_signal() => interrupt(signal, &server, &logs).await,
        () = tokio::time::sleep_until(deadline) => {
            let connections = server.connections();
            tracing::warn!(connections, "shutdown timed out");
            cut_off(&server, &logs).await
        }
    }
}

/// Stops the service immediately, because of a second signal.
async fn interrupt(signal: StopSignal, server: &Server, logs: &BackgroundWriter) -> ExitCode {
    let connections = server.connections();
    tracing::warn!(signal = signal.name(), connections, "shutdown interrupted");
    cut_off(server, logs).await
}

async fn cut_off(server: &Server, logs: &BackgroundWriter) -> ExitCode {
    let cleanup_deadline = Instant::now() + CLEANUP_LIMIT;
    server.cut_off();
    let cleanup = async {
        // Each request that was cut off logs its line before its connection closes.
        server.closed().await;
        logs.flush().await;
    };
    // An error means that something is slow or blocked. The process exits anyway.
    let _ = tokio::time::timeout_at(cleanup_deadline, cleanup).await;
    ExitCode::FAILURE
}
