use std::{panic::AssertUnwindSafe, time::Instant};

use axum::{
    extract::{MatchedPath, Request},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use futures_util::FutureExt;
use tracing::Instrument;
use uuid::Uuid;

use crate::{
    error::{self, Error},
    headers::single_value,
    logging::{self, RequestIds},
    telemetry::{Metrics, RequestTelemetry, known_method},
};

const X_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");
pub const X_CORRELATION_ID: HeaderName = HeaderName::from_static("x-correlation-id");

/// The longest correlation ID that is accepted from a caller.
pub const CORRELATION_ID_MAX_LENGTH: usize = 128;
/// The characters that a caller's correlation ID can have, as a regular expression for the API
/// description. Keep it in step with [`accepted_correlation_id`].
pub const CORRELATION_ID_PATTERN: &str = "^[A-Za-z0-9._-]+$";

/// Add it to a response as an [`axum::Extension`] to log its request line at `DEBUG` instead of
/// `INFO`. For routes that are called often and tell little, such as health checks. An error
/// status keeps its level.
#[derive(Clone)]
pub struct Quiet;

/// Logs one line per request, once its response is ready to send. Adds the request's IDs to
/// every line written during it, and to the response. If telemetry is on, also gives the request
/// its span, and measures it with `metrics`.
pub async fn log_request(metrics: Option<Metrics>, request: Request, next: Next) -> Response {
    let ids = RequestIds {
        // An incoming request ID is ignored: see ADR 0002.
        request_id: generate_id(),
        correlation_id: accepted_correlation_id(request.headers()).unwrap_or_else(generate_id),
    };
    let RequestIds {
        request_id,
        correlation_id,
    } = ids.clone();
    let span = logging::request_span(ids.clone());
    let telemetry = RequestTelemetry::start(&span, &request, &ids, metrics.as_ref());
    if let Some(trace_ids) = telemetry.trace_ids() {
        logging::add_trace_ids(&span, trace_ids);
    }

    let mut response = async {
        let mut line = RequestLine::start(&request, telemetry);
        // The panic itself is logged by `logging::report_panics`.
        let mut response = AssertUnwindSafe(next.run(request))
            .catch_unwind()
            .await
            .unwrap_or_else(|_| Error::from("the handler panicked").into_response());
        let error = error::write_body(&mut response, &request_id);
        line.expected = error.as_ref().is_some_and(|error| error.is_expected());
        line.error = error.and_then(|error| error.logged_error());
        line.status = Some(response.status());
        line.quiet = response.extensions().get::<Quiet>().is_some();
        response
    }
    .instrument(span)
    .await;

    let headers = response.headers_mut();
    headers.insert(X_REQUEST_ID, header_value(&request_id));
    headers.insert(X_CORRELATION_ID, header_value(&correlation_id));
    response
}

fn generate_id() -> String {
    Uuid::now_v7().to_string()
}

/// The caller's correlation ID, if it sent exactly one and it is safe to log.
fn accepted_correlation_id(headers: &HeaderMap) -> Option<String> {
    let value = single_value(headers, X_CORRELATION_ID)?.to_str().ok()?;
    let valid = (1..=CORRELATION_ID_MAX_LENGTH).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte));
    valid.then(|| value.to_owned())
}

fn header_value(id: &str) -> HeaderValue {
    HeaderValue::from_str(id).expect("an ID should contain only characters allowed in a header")
}

/// Logs the request, and records it for telemetry, when dropped, because a request whose client
/// disconnects never finishes: the server drops it.
struct RequestLine {
    /// One that OpenTelemetry knows, or `_OTHER`, because a client can make up any other.
    method: &'static str,
    /// The pattern of the matched route. Never the real path, which the client chooses.
    route: Option<MatchedPath>,
    started: Instant,
    /// `None` until the response is ready.
    status: Option<StatusCode>,
    /// Whether the response has [`Quiet`].
    quiet: bool,
    /// Whether a 5xx status is part of normal operation.
    expected: bool,
    /// What went wrong, if it is the fault of the service.
    error: Option<String>,
    telemetry: RequestTelemetry,
}

impl RequestLine {
    fn start(request: &Request, telemetry: RequestTelemetry) -> Self {
        Self {
            method: known_method(request.method()).unwrap_or("_OTHER"),
            route: request.extensions().get::<MatchedPath>().cloned(),
            started: Instant::now(),
            status: None,
            quiet: false,
            expected: false,
            error: None,
            telemetry,
        }
    }
}

impl Drop for RequestLine {
    fn drop(&mut self) {
        // The same for the line and the metric.
        let duration = self.started.elapsed();
        self.telemetry.end(self.status, duration);
        let Self {
            method,
            route,
            error,
            ..
        } = self;
        // Named as the fields of the line are. Those that are `None` are left out of it.
        let http_request_method = *method;
        let http_route = route.as_ref().map(MatchedPath::as_str);
        // In milliseconds with three decimals, so that a fast request is not 0.
        let duration_ms = duration.as_micros() as f64 / 1000.0;
        let http_response_status_code = self.status.map(|status| status.as_u16());
        match http_response_status_code {
            None => {
                tracing::warn!(http_request_method, http_route, duration_ms, "http request")
            }
            Some(500..=599) if !self.expected => tracing::error!(
                http_request_method,
                http_route,
                http_response_status_code,
                duration_ms,
                error,
                "http request"
            ),
            Some(..=399) if self.quiet => tracing::debug!(
                http_request_method,
                http_route,
                http_response_status_code,
                duration_ms,
                "http request"
            ),
            Some(_) => tracing::info!(
                http_request_method,
                http_route,
                http_response_status_code,
                duration_ms,
                "http request"
            ),
        }
    }
}
