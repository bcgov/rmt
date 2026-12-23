use std::time::Duration;

use axum::{Router, serve::Listener};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use tokio::net::{TcpListener, TcpStream};

/// Serves `router` on every connection, forever.
///
/// Used instead of `axum::serve`, which cannot limit how long headers take: see ADR 0003.
pub async fn run(mut listener: TcpListener, router: Router, header_timeout: Duration) -> ! {
    loop {
        // Axum's `accept`, unlike Tokio's, handles errors itself: it retries, after a pause if
        // the process is out of resources.
        let (stream, _) = Listener::accept(&mut listener).await;
        tokio::spawn(serve_connection(stream, router.clone(), header_timeout));
    }
}

async fn serve_connection(stream: TcpStream, router: Router, header_timeout: Duration) {
    let result = http1::Builder::new()
        .timer(TokioTimer::new())
        // Also closes a connection that stays idle for this long between requests.
        .header_read_timeout(header_timeout)
        .serve_connection(TokioIo::new(stream), TowerToHyperService::new(router))
        // As `axum::serve` does. Lets a route take over its connection, for example for WebSockets.
        .with_upgrades()
        .await;
    if let Err(error) = result {
        // Not a problem of the service: usually an idle connection, or a client that left.
        tracing::debug!(%error, "connection closed");
    }
}
