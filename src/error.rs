use std::sync::Arc;

use axum::{
    body::{Body, HttpBody},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use utoipa::ToSchema;

/// The content type of an error response.
pub const PROBLEM_JSON: &str = "application/problem+json";

/// The body of an error response, in the format of RFC 9457.
// The fields are in the order that clients have always received them.
#[derive(Serialize, ToSchema)]
pub struct Problem<'a> {
    /// An explanation written for the client.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    detail: Option<&'a str>,
    /// The ID of the request, as in the `X-Request-ID` header.
    request_id: &'a str,
    /// The HTTP status.
    status: u16,
    /// The standard phrase for the status.
    title: &'a str,
}

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Why a request failed. Return it from a handler to send the standard error response.
#[derive(Debug)]
pub enum Error {
    NotFound {
        /// Sent to the client, so write it for them. Never include an internal cause.
        detail: Option<String>,
    },
    MethodNotAllowed,
    /// The request body is larger than the request body limit.
    BodyTooLarge,
    /// The request took longer than the request timeout.
    Timeout,
    /// The service has been told to stop. Only for `/readyz`, because other requests are still
    /// served. Expected, so its request line is not an `ERROR`.
    ShuttingDown,
    /// An upstream took too long to answer. The client never sees the cause, which goes to the
    /// request line.
    UpstreamTimeout {
        cause: String,
    },
    /// A call to an upstream failed in another way, or returned a status that the handler does not
    /// want. The client never sees the cause, which goes to the request line.
    UpstreamFailed {
        cause: String,
    },
    /// Any unexpected error. The client never sees the cause, which goes to the request line.
    Internal(BoxError),
}

impl Error {
    fn status(&self) -> StatusCode {
        match self {
            Self::NotFound { .. } => StatusCode::NOT_FOUND,
            Self::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
            Self::BodyTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::Timeout | Self::ShuttingDown => StatusCode::SERVICE_UNAVAILABLE,
            Self::UpstreamTimeout { .. } => StatusCode::GATEWAY_TIMEOUT,
            Self::UpstreamFailed { .. } => StatusCode::BAD_GATEWAY,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// An explanation for the client.
    fn detail(&self) -> Option<&str> {
        match self {
            Self::NotFound { detail } => detail.as_deref(),
            Self::ShuttingDown => Some("the service is shutting down"),
            _ => None,
        }
    }

    /// The error that a response came from, until [`write_body`] removes it.
    pub fn of(response: &Response) -> Option<&Self> {
        response.extensions().get::<Arc<Self>>().map(Arc::as_ref)
    }

    /// Turns a response into the one for this error, keeping its other headers.
    pub fn replace(self, response: &mut Response) {
        *response.status_mut() = self.status();
        response.extensions_mut().insert(Arc::new(self));
    }

    /// Whether the error is part of normal operation, although its status is a 5xx.
    pub fn is_expected(&self) -> bool {
        matches!(self, Self::ShuttingDown)
    }

    /// What to log about an error that is not the client's fault: for an unexpected error, the full
    /// chain of causes, outermost first.
    pub fn logged_error(&self) -> Option<String> {
        let error = match self {
            Self::NotFound { .. }
            | Self::MethodNotAllowed
            | Self::BodyTooLarge
            | Self::ShuttingDown => return None,
            Self::Timeout => return Some("the request timed out".to_owned()),
            Self::UpstreamTimeout { cause } | Self::UpstreamFailed { cause } => {
                return Some(cause.clone());
            }
            Self::Internal(error) => error,
        };
        Some(chain(error.as_ref()))
    }
}

/// The error and its causes, outermost first, as log lines have them.
pub fn chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut causes = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        causes.push_str(": ");
        causes.push_str(&cause.to_string());
        source = cause.source();
    }
    causes
}

/// Lets handlers use `?` on any error. For this to compile, [`Error`] must not implement
/// [`std::error::Error`].
impl<E: Into<BoxError>> From<E> for Error {
    fn from(error: E) -> Self {
        Self::Internal(error.into())
    }
}

impl IntoResponse for Error {
    /// Leaves the body to [`write_body`], because it needs the request ID.
    fn into_response(self) -> Response {
        let mut response = Response::default();
        self.replace(&mut response);
        response
    }
}

/// Gives an error response its RFC 9457 body, unless it already has a body or its status has no
/// standard phrase. Returns the [`Error`] that the response came from, if any.
pub fn write_body(response: &mut Response, request_id: &str) -> Option<Arc<Error>> {
    let error = response.extensions_mut().remove::<Arc<Error>>();
    let status = match &error {
        Some(error) => error.status(),
        None => {
            let status = response.status();
            let is_error = status.is_client_error() || status.is_server_error();
            if !is_error || !has_empty_body(response) {
                return None;
            }
            status
        }
    };
    // Every `Error` has a standard phrase, but a handler can return any status.
    let title = status.canonical_reason()?;
    let problem = Problem {
        detail: error.as_deref().and_then(Error::detail),
        request_id,
        status: status.as_u16(),
        title,
    };
    let body = serde_json::to_vec(&problem).expect("the error body should be JSON");
    *response.body_mut() = Body::from(body);
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(PROBLEM_JSON));
    // Axum sets the length of the new body, but only if there is none.
    headers.remove(header::CONTENT_LENGTH);
    error
}

/// Only if the body is known to be empty: a streamed body may have content.
fn has_empty_body(response: &Response) -> bool {
    // A HEAD response can have its body already removed, but its length still describes it.
    let length = response.headers().get(header::CONTENT_LENGTH);
    response.body().size_hint().exact() == Some(0) && length.is_none_or(is_zero)
}

/// A length is one or more digits, so `00` is also zero.
fn is_zero(length: &HeaderValue) -> bool {
    !length.is_empty() && length.as_bytes().iter().all(|&digit| digit == b'0')
}
