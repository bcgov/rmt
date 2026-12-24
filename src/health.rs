//! Health checks: what a platform asks to decide whether to restart an instance, and whether to
//! send it traffic.

use axum::{
    Extension,
    extract::State,
    http::header,
    response::{IntoResponse, Response},
};

use crate::{error::Error, request_log::Quiet, shutdown::Stopping};

pub const LIVEZ: &str = "/livez";
pub const READYZ: &str = "/readyz";

/// Whether the route is a health check, which telemetry leaves out.
pub fn is_check(route: &str) -> bool {
    [LIVEZ, READYZ].contains(&route)
}

/// Liveness. Never check a dependency here: its outage would restart every instance.
pub async fn livez() -> Response {
    ok()
}

/// Readiness. Fails once the service has been told to stop.
pub async fn readyz(State(stopping): State<Stopping>) -> Response {
    if stopping.has_started() {
        return Error::ShuttingDown.into_response();
    }
    ok()
}

fn ok() -> Response {
    (
        // Platforms call these every few seconds.
        Extension(Quiet),
        [(header::CONTENT_TYPE, "application/json")],
        r#"{"status":"ok"}"#,
    )
        .into_response()
}
