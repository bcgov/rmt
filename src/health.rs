//! Health checks: what a platform asks to decide whether to restart an instance, and whether to
//! send it traffic.

use axum::{
    Extension,
    http::header,
    response::{IntoResponse, Response},
};

use crate::request_log::Quiet;

/// Liveness. Never check a dependency here: its outage would restart every instance.
pub async fn livez() -> Response {
    ok()
}

/// Readiness.
pub async fn readyz() -> Response {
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
