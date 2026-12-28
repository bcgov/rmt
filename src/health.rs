//! Health checks: what a platform asks to decide whether to restart an instance, and whether to
//! send it traffic.

use axum::{
    Extension,
    extract::State,
    http::header,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use utoipa::ToSchema;

use crate::{
    error::{Error, PROBLEM_JSON, Problem},
    request_log::Quiet,
    shutdown::Stopping,
};

pub const LIVEZ: &str = "/livez";
pub const READYZ: &str = "/readyz";
/// Groups the health checks in the API description.
const TAG: &str = "Health checks";

/// The answer of a successful health check.
#[derive(Serialize, ToSchema)]
pub struct HealthCheck {
    /// Always `ok`.
    status: &'static str,
}

/// Whether the route is a health check, which telemetry leaves out.
pub fn is_check(route: &str) -> bool {
    [LIVEZ, READYZ].contains(&route)
}

/// Liveness: whether the service can still answer requests.
///
/// Restart an instance that does not.
// Never check a dependency here: its outage would restart every instance.
#[utoipa::path(
    get,
    path = LIVEZ,
    tag = TAG,
    responses((status = 200, description = "The service can answer requests", body = HealthCheck)),
)]
pub async fn livez() -> Response {
    ok()
}

/// Readiness: whether this instance should receive new traffic.
///
/// Send traffic to other instances while it fails.
#[utoipa::path(
    get,
    path = READYZ,
    tag = TAG,
    responses(
        (status = 200, description = "Ready for new traffic", body = HealthCheck),
        (status = 503, description = "The service is shutting down, or the request took too long", body = Problem, content_type = PROBLEM_JSON),
    ),
)]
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
        serde_json::to_string(&HealthCheck { status: "ok" })
            .expect("the health body should be JSON"),
    )
        .into_response()
}
