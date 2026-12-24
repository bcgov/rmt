//! Reading request headers.

use axum::http::{HeaderMap, HeaderValue, header::AsHeaderName};

/// The value of a header that was sent exactly once. A repeated one has no value that is safe to
/// pick.
pub fn single_value(headers: &HeaderMap, name: impl AsHeaderName) -> Option<&HeaderValue> {
    let mut values = headers.get_all(name).iter();
    match (values.next(), values.next()) {
        (Some(value), None) => Some(value),
        _ => None,
    }
}
