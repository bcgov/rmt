use std::{
    error::Error as StdError,
    iter,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use axum::{
    body::{Body, HttpBody},
    extract::{DefaultBodyLimit, Request},
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use futures_util::{FutureExt, StreamExt, stream};
use http_body_util::{BodyExt, BodyStream, LengthLimitError, Limited, StreamBody};

use crate::error::Error;

/// What an Axum extractor sends when a body passes the limit. Nothing else identifies the
/// response, so a test checks that this is still the text.
pub const EXTRACTOR_REJECTION: &str = "Failed to buffer the request body: length limit exceeded";

/// Limits how many bytes a request body can have.
pub async fn limit_body(limit: usize, request: Request, next: Next) -> Response {
    if declared_length(&request).is_some_and(|length| length > limit as u64) {
        return Error::BodyTooLarge.into_response();
    }

    // A handler can have limits of its own, whose errors look the same. This tells them apart.
    let passed_limit = Arc::new(AtomicBool::new(false));
    let mut request = request.map(|body| {
        let passed_limit = passed_limit.clone();
        Body::new(Limited::new(body, limit).map_err(move |error| {
            if error.is::<LengthLimitError>() {
                passed_limit.store(true, Ordering::Relaxed);
            }
            error
        }))
    });

    // Otherwise extractors would also apply Axum's own limit of 2 MB.
    DefaultBodyLimit::disable().apply(&mut request);

    let mut response = next.run(request).await;
    if passed_limit.load(Ordering::Relaxed)
        && (is_returned_limit_error(&response) || is_extractor_rejection(&mut response))
    {
        Error::BodyTooLarge.replace(&mut response);
    }
    response
}

fn declared_length(request: &Request) -> Option<u64> {
    let length = request.headers().get(header::CONTENT_LENGTH)?;
    length.to_str().ok()?.parse().ok()
}

/// Whether the handler used `?` on the error from reading the body, with or without adding
/// context to it.
fn is_returned_limit_error(response: &Response) -> bool {
    let Some(Error::Internal(error)) = Error::of(response) else {
        return false;
    };
    let outermost: &(dyn StdError + 'static) = error.as_ref();
    iter::successors(Some(outermost), |&error| error.source())
        .any(|error| error.is::<LengthLimitError>())
}

/// Leaves the content of the response as it was, and never waits for it: the text of an extractor
/// is ready at once, but a handler can stream a response of the same length.
fn is_extractor_rejection(response: &mut Response) -> bool {
    if response.status() != StatusCode::PAYLOAD_TOO_LARGE
        || response.body().size_hint().exact() != Some(EXTRACTOR_REJECTION.len() as u64)
    {
        return false;
    }
    let Some(first) = response.body_mut().frame().now_or_never() else {
        return false;
    };
    let matches = matches!(&first, Some(Ok(frame))
        if frame.data_ref().is_some_and(|data| data == EXTRACTOR_REJECTION));
    // Reading took the first part of the body, so put it back.
    let rest = BodyStream::new(std::mem::take(response.body_mut()));
    *response.body_mut() = Body::new(StreamBody::new(stream::iter(first).chain(rest)));
    // The new body does not know its length, so Axum would no longer declare it.
    response
        .headers_mut()
        .entry(header::CONTENT_LENGTH)
        .or_insert(HeaderValue::from(EXTRACTOR_REJECTION.len()));
    matches
}
