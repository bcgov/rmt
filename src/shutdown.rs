use std::{io, process::ExitCode, time::Duration};

use tokio::signal::unix::{Signal, SignalKind, signal};

use crate::server::Server;

/// The signals that stop the service.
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

    /// Waits for the next signal, and returns its name.
    pub async fn next(&mut self) -> &'static str {
        tokio::select! {
            _ = self.terminate.recv() => "SIGTERM",
            _ = self.interrupt.recv() => "SIGINT",
        }
    }
}

/// Lets `server` run until a signal arrives, then stops it. Returns the exit code of the service:
/// a failure if requests may have been cut off, by the timeout or by a second signal.
///
/// Run it on a runtime that no handler uses, so that blocking code cannot delay it.
pub async fn stop_on_signal(
    mut server: Server,
    timeout: Duration,
    mut next_signal: impl AsyncFnMut() -> &'static str,
) -> ExitCode {
    let signal = next_signal().await;
    tracing::info!(signal, "shutting down");
    server.close();

    tokio::select! {
        biased;
        () = server.closed() => {
            tracing::info!("stopped");
            return ExitCode::SUCCESS;
        }
        signal = next_signal() => {
            let connections = server.connections();
            tracing::warn!(signal, connections, "shutdown interrupted");
        }
        () = tokio::time::sleep(timeout) => {
            let connections = server.connections();
            tracing::warn!(connections, "shutdown timed out");
        }
    }
    server.cut_off().await;
    ExitCode::FAILURE
}
