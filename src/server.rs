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
    task::JoinHandle,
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

/// How long to wait for connections to close after cutting them off. Only blocking code, which
/// cannot be interrupted, takes this long.
const CUT_OFF_LIMIT: Duration = Duration::from_millis(100);

/// A running server.
///
/// Used instead of `axum::serve`, which cannot limit how long headers take: see ADR 0003.
pub struct Server {
    accepting: JoinHandle<()>,
    /// Each open connection holds one receiver, so they can be counted and waited for.
    phase: watch::Sender<Phase>,
}

impl Server {
    /// Serves `router` on every connection, as tasks on `runtime`.
    pub fn start(
        runtime: &Handle,
        listener: TcpListener,
        router: Router,
        header_timeout: Duration,
    ) -> Self {
        let phase = watch::Sender::new(Phase::Serve);
        let accepting = runtime.spawn(accept(listener, router, header_timeout, phase.clone()));
        Self { accepting, phase }
    }

    /// Closes the port and every idle connection. Running requests continue.
    pub fn close(&self) {
        // Drops the listener, once a worker is free to do it.
        self.accepting.abort();
        self.phase.send_replace(Phase::Finish);
    }

    /// Waits until the port and every connection are closed. Call [`Server::close`] first.
    ///
    /// A connection that a route has taken over, for example for WebSockets, does not count.
    pub async fn closed(&mut self) {
        // Until it ends, it can still add a connection.
        if !self.accepting.is_finished() {
            // Fails because it was aborted.
            let _ = (&mut self.accepting).await;
        }
        self.phase.closed().await;
    }

    /// The number of open connections, without those that a route has taken over.
    pub fn connections(&self) -> usize {
        self.phase.receiver_count()
    }

    /// Closes every connection now. Dropping a running request logs its line.
    pub async fn cut_off(mut self) {
        self.phase.send_replace(Phase::CutOff);
        // An error means that blocking code is still running. The process exits anyway.
        let _ = tokio::time::timeout(CUT_OFF_LIMIT, self.closed()).await;
    }
}

async fn accept(
    mut listener: TcpListener,
    router: Router,
    header_timeout: Duration,
    phase: watch::Sender<Phase>,
) {
    loop {
        // Axum's `accept`, unlike Tokio's, handles errors itself: it retries, after a pause if
        // the process is out of resources.
        let (stream, _) = Listener::accept(&mut listener).await;
        tokio::spawn(serve_connection(
            stream,
            router.clone(),
            header_timeout,
            phase.subscribe(),
        ));
    }
}

async fn serve_connection(
    stream: TcpStream,
    router: Router,
    header_timeout: Duration,
    mut phase: watch::Receiver<Phase>,
) {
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
