use std::{pin::pin, time::Duration};

use axum::{Router, serve::Listener};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use tokio::{
    net::{TcpListener, TcpStream},
    runtime::Handle,
    sync::watch,
};

/// What every connection should do.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Phase {
    Serve,
    /// Finish the running request, if there is one, and close.
    Finish,
    /// Close now, even during a request.
    CutOff,
}

/// Serves connections as tasks on a runtime of its own.
///
/// Used instead of `axum::serve`, which cannot limit how long headers take: see ADR 0003.
pub struct Server {
    workers: Handle,
    router: Router,
    header_timeout: Duration,
    /// Each open connection holds one receiver, so they can be counted and waited for.
    phase: watch::Sender<Phase>,
}

impl Server {
    pub fn new(workers: Handle, router: Router, header_timeout: Duration) -> Self {
        Self {
            workers,
            router,
            header_timeout,
            phase: watch::Sender::new(Phase::Serve),
        }
    }

    /// Accepts connections, until dropped.
    ///
    /// The caller owns `listener`, so that it can close the port even if no worker is free.
    pub async fn accept(&self, listener: &mut TcpListener) -> ! {
        loop {
            // Axum's `accept`, unlike Tokio's, handles errors itself: it retries, after a pause
            // if the process is out of resources.
            let (stream, _) = Listener::accept(listener).await;
            // The stream belongs to the caller's runtime. A worker adds it to its own.
            match stream.into_std() {
                Ok(stream) => drop(self.workers.spawn(serve_connection(
                    stream,
                    self.router.clone(),
                    self.header_timeout,
                    self.phase.subscribe(),
                ))),
                Err(error) => tracing::debug!(%error, "connection closed"),
            }
        }
    }

    /// Closes every idle connection. Running requests continue.
    pub fn finish(&self) {
        self.phase.send_replace(Phase::Finish);
    }

    /// Closes every connection. Dropping a running request logs its line.
    pub fn cut_off(&self) {
        self.phase.send_replace(Phase::CutOff);
    }

    /// Waits until every connection is closed.
    ///
    /// A connection that a route has taken over, for example for WebSockets, does not count.
    pub async fn closed(&self) {
        self.phase.closed().await;
    }

    /// The number of open connections, without those that a route has taken over.
    pub fn connections(&self) -> usize {
        self.phase.receiver_count()
    }
}

async fn serve_connection(
    stream: std::net::TcpStream,
    router: Router,
    header_timeout: Duration,
    mut phase: watch::Receiver<Phase>,
) {
    let stream = match TcpStream::from_std(stream) {
        Ok(stream) => stream,
        Err(error) => {
            tracing::debug!(%error, "connection closed");
            return;
        }
    };
    let mut connection = pin!(
        http1::Builder::new()
            .timer(TokioTimer::new())
            // Also closes a connection that stays idle for this long between requests.
            .header_read_timeout(header_timeout)
            .serve_connection(TokioIo::new(stream), TowerToHyperService::new(router))
            // As `axum::serve` does. Lets a route take over its connection, for example for
            // WebSockets.
            .with_upgrades()
    );
    let result = tokio::select! {
        // First, so that a request that Tokio already knows has arrived is started, not dropped.
        biased;
        result = connection.as_mut() => result,
        () = reached(&mut phase, Phase::Finish) => {
            connection.as_mut().graceful_shutdown();
            tokio::select! {
                biased;
                result = connection => result,
                () = reached(&mut phase, Phase::CutOff) => return,
            }
        }
    };
    if let Err(error) = result {
        // Not a problem of the service: usually an idle connection, or a client that left.
        tracing::debug!(%error, "connection closed");
    }
}

async fn reached(phase: &mut watch::Receiver<Phase>, wanted: Phase) {
    // Fails if the server is gone, which also means that the connection should end.
    let _ = phase.wait_for(|phase| *phase >= wanted).await;
}
