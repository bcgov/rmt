use std::{panic::AssertUnwindSafe, time::Instant};

use axum::{
    extract::Request,
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use futures_util::FutureExt;
use tracing::Instrument;
use uuid::Uuid;

use crate::{
    error::{self, Error},
    logging::{self, RequestIds},
    telemetry::{Metrics, RequestTelemetry},
};

const X_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");
const X_CORRELATION_ID: HeaderName = HeaderName::from_static("x-correlation-id");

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
    let mut values = headers.get_all(X_CORRELATION_ID).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return None;
    };
    let value = value.to_str().ok()?;
    let valid = (1..=128).contains(&value.len())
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
    method: Method,
    path: String,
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
            method: request.method().clone(),
            // Without the query string, which may hold secrets.
            path: request.uri().path().to_owned(),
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
            path,
            error,
            ..
        } = self;
        let duration_ms = duration.as_millis() as u64;
        let status = self.status.map(|status| status.as_u16());
        match status {
            None => tracing::warn!(%method, path, duration_ms, "request"),
            Some(500..=599) if !self.expected => {
                tracing::error!(%method, path, status, duration_ms, error, "request")
            }
            Some(..=399) if self.quiet => {
                tracing::debug!(%method, path, status, duration_ms, "request")
            }
            Some(_) => tracing::info!(%method, path, status, duration_ms, "request"),
        }
    }
}
