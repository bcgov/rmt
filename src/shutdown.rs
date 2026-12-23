use std::{io, process::ExitCode, time::Duration};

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

/// How long to wait for something that should happen at once, before treating it as blocked: a
/// connection that closes when it is cut off, or the last log lines.
const BLOCKED_AFTER: Duration = Duration::from_millis(10);

/// Serves connections from `listener` until a signal arrives, then stops. Returns the exit code of
/// the service: a failure if requests may have been cut off, by the timeout or by a second signal.
///
/// Run it on a runtime that no handler uses, on a thread whose log lines go through `logs`.
/// Otherwise blocking code or a stalled stdout can delay it.
pub async fn serve_until_stopped(
    server: Server,
    mut listener: TcpListener,
    timeout: Duration,
    logs: BackgroundWriter,
    mut next_signal: impl AsyncFnMut() -> StopSignal,
) -> ExitCode {
    let signal = tokio::select! {
        biased;
        signal = next_signal() => signal,
        never = server.accept(&mut listener) => never,
    };
    tracing::info!(signal = signal.name(), "shutting down");
    drop(listener);
    server.finish();

    let deadline = Instant::now() + timeout;
    tokio::select! {
        biased;
        () = server.closed() => {
            tracing::info!("stopped");
            return tokio::select! {
                biased;
                // An error means that stdout is blocked. The process exits anyway.
                _ = tokio::time::timeout_at(deadline + BLOCKED_AFTER, logs.flush()) => {
                    ExitCode::SUCCESS
                }
                _ = next_signal() => ExitCode::FAILURE,
            };
        }
        signal = next_signal() => {
            let connections = server.connections();
            tracing::warn!(signal = signal.name(), connections, "shutdown interrupted");
        }
        () = tokio::time::sleep_until(deadline) => {
            let connections = server.connections();
            tracing::warn!(connections, "shutdown timed out");
        }
    }

    server.cut_off();
    // Lets each request that was cut off log its line. Those that do not close are running
    // blocking code.
    loop {
        let before = server.connections();
        let closed = tokio::time::timeout(BLOCKED_AFTER, server.closed()).await;
        if closed.is_ok() || server.connections() == before {
            break;
        }
    }
    let _ = tokio::time::timeout(BLOCKED_AFTER, logs.flush()).await;
    ExitCode::FAILURE
}
