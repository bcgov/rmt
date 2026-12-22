use std::sync::Arc;

use axum::{
    body::Body,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde_json::json;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Why a request failed. Return it from a handler to send the standard error response.
#[derive(Debug)]
pub enum Error {
    NotFound {
        /// Sent to the client, so write it for them. Never include an internal cause.
        detail: Option<String>,
    },
    MethodNotAllowed,
    /// Any unexpected error. The client never sees the cause, which goes to the request line.
    Internal(BoxError),
}

impl Error {
    fn status(&self) -> StatusCode {
        match self {
            Self::NotFound { .. } => StatusCode::NOT_FOUND,
            Self::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
            Self::Internal(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// The full chain of causes of an unexpected error, outermost first.
    pub fn causes(&self) -> Option<String> {
        let Self::Internal(error) = self else {
            return None;
        };
        let mut causes = error.to_string();
        let mut source = error.source();
        while let Some(cause) = source {
            causes.push_str(": ");
            causes.push_str(&cause.to_string());
            source = cause.source();
        }
        Some(causes)
    }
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
        let mut response = self.status().into_response();
        response.extensions_mut().insert(Arc::new(self));
        response
    }
}

/// If `response` came from an [`Error`], gives it an RFC 9457 body and returns the error.
pub fn write_body(response: &mut Response, request_id: &str) -> Option<Arc<Error>> {
    let error = response.extensions_mut().remove::<Arc<Error>>()?;
    let status = error.status();
    let mut body = json!({
        "title": status.canonical_reason(),
        "status": status.as_u16(),
        "request_id": request_id,
    });
    if let Error::NotFound {
        detail: Some(detail),
    } = &*error
    {
        body["detail"] = detail.as_str().into();
    }
    *response.body_mut() = Body::from(body.to_string());
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    Some(error)
}
