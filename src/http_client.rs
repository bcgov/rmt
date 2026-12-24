//! Calls other services over HTTP. See "HTTP client" in `README.md`.

use std::time::Duration;

use axum::body::Bytes;
use percent_encoding::percent_decode_str;
use reqwest::{
    Method, StatusCode, Url,
    header::{HeaderMap, HeaderName, HeaderValue},
    redirect, retry,
};
use tokio::time::timeout;

use crate::error::{self, Error};

/// What a call to one upstream can use. To change one limit, take the rest from the default.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// To open a connection, including the TLS handshake. Part of the attempt timeout.
    pub connection_timeout: Duration,
    /// See "Attempt timeout" in `GLOSSARY.md`.
    pub attempt_timeout: Duration,
    /// See "Call timeout" in `GLOSSARY.md`. Keep it below the request timeout.
    pub call_timeout: Duration,
    /// The largest response body, in bytes.
    pub response_body: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connection_timeout: Duration::from_secs(1),
            attempt_timeout: Duration::from_secs(2),
            call_timeout: Duration::from_secs(7),
            response_body: 1024 * 1024,
        }
    }
}

/// Calls one upstream. Create it once, at startup, and clone it: clones share their connections.
///
/// The library's own client stays private, so that no caller can turn off the verification of
/// certificates or read a body without a limit.
#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    limits: Limits,
}

impl Client {
    /// Panics if the system has no trusted certificates, even if the upstream uses `http://`.
    pub fn new(limits: Limits) -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(limits.connection_timeout)
            // A redirect could take credentials to another host.
            .redirect(redirect::Policy::none())
            .no_proxy()
            // One case remains, which cannot be turned off: if a reused connection turns out to
            // be closed before any of the request was sent, the library opens a new one.
            .retry(retry::never())
            .build()
            .expect("the HTTP client should start");
        Self { http, limits }
    }

    pub fn get(&self, url: &str) -> Request {
        self.request(Method::GET, url)
    }

    /// An invalid URL fails the call when it is sent.
    pub fn request(&self, method: Method, url: &str) -> Request {
        Request {
            // Before the library reads the URL, because it changes the credentials in it.
            readable_credentials: Url::parse(url)
                .map_or(true, |url| has_readable_credentials(&url)),
            http: self.http.request(method, url),
            limits: self.limits,
        }
    }
}

/// A request that has not been sent yet.
#[must_use = "a request does nothing until it is sent"]
pub struct Request {
    http: reqwest::RequestBuilder,
    /// See [`has_readable_credentials`].
    readable_credentials: bool,
    limits: Limits,
}

impl Request {
    pub fn header(mut self, name: HeaderName, value: HeaderValue) -> Self {
        self.http = self.http.header(name, value);
        self
    }

    pub fn body(mut self, body: impl Into<Bytes>) -> Self {
        self.http = self.http.body(body.into());
        self
    }

    /// Makes the call, and reads the whole response. Any status is a success here: see
    /// [`Response::require_success`].
    pub async fn send(self) -> Result<Response, CallError> {
        let Self {
            http,
            readable_credentials,
            limits,
        } = self;
        let (client, request) = http.build_split();
        let request = request.map_err(|error| CallError::from_library("a call failed", error))?;
        let upstream = host_and_port(request.url());
        let failed = format!("call to {upstream} failed");
        if request.method() == Method::CONNECT {
            // It has no use here, and the library would log its path and query string at `WARN`.
            return Err(CallError::Failed(format!(
                "{failed}: CONNECT is not supported"
            )));
        }
        if !readable_credentials {
            return Err(CallError::Failed(format!(
                "{failed}: the credentials in the URL are not valid UTF-8"
            )));
        }

        let attempt = timeout(
            limits.attempt_timeout,
            attempt(&client, request, limits.response_body, &failed),
        );
        let (status, headers, body) = match timeout(limits.call_timeout, attempt).await {
            Ok(Ok(result)) => result?,
            Ok(Err(_)) => {
                return Err(CallError::Timeout(format!(
                    "{failed}: the attempt timed out"
                )));
            }
            Err(_) => return Err(CallError::Timeout(format!("{failed}: the call timed out"))),
        };
        Ok(Response {
            status,
            headers,
            body,
            upstream,
        })
    }
}

/// Whether the library can decode the credentials in a URL, to send them in a header. Otherwise it
/// would drop the password, or leave both in the URL, which is logged at `TRACE`.
fn has_readable_credentials(url: &Url) -> bool {
    [url.username(), url.password().unwrap_or_default()]
        .iter()
        .all(|part| percent_decode_str(part).decode_utf8().is_ok())
}

async fn attempt(
    client: &reqwest::Client,
    request: reqwest::Request,
    body_limit: usize,
    failed: &str,
) -> Result<(StatusCode, HeaderMap, Bytes), CallError> {
    let library_error = |error| CallError::from_library(failed, error);
    let too_large = || {
        CallError::Failed(format!(
            "{failed}: the response body is over the limit of {body_limit} bytes"
        ))
    };

    let mut response = client.execute(request).await.map_err(library_error)?;
    // The length of the body that follows, so 0 for HEAD, whatever its header says.
    if response
        .content_length()
        .is_some_and(|length| length > body_limit as u64)
    {
        return Err(too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(library_error)? {
        if chunk.len() > body_limit - body.len() {
            return Err(too_large());
        }
        body.extend_from_slice(&chunk);
    }
    let headers = std::mem::take(response.headers_mut());
    Ok((response.status(), headers, body.into()))
}

/// Names the upstream in errors, without the parts of its URL that may be secret.
fn host_and_port(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port_or_known_default() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

/// The final response of a call. Its body has been read.
pub struct Response {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Bytes,
    upstream: String,
}

impl Response {
    /// Turns any status but a 2xx into an error. Check first for others that are valid answers,
    /// such as a 404.
    pub fn require_success(self) -> Result<Self, CallError> {
        if self.status.is_success() {
            return Ok(self);
        }
        Err(CallError::Failed(format!(
            "call to {} failed: the status is {}",
            self.upstream,
            self.status.as_u16()
        )))
    }
}

/// Why a call failed. Has the cause, for logs only: it can name internal hosts, but never has the
/// path, query string or credentials of the URL, a header or a body.
///
/// Must not implement [`std::error::Error`]. `?` would then turn it into an [`Error::Internal`].
#[derive(Debug)]
pub enum CallError {
    /// The upstream was too slow: the connection, attempt or call timeout expired.
    Timeout(String),
    /// Anything else, including a status that [`Response::require_success`] rejects.
    Failed(String),
}

impl CallError {
    fn from_library(failed: &str, error: reqwest::Error) -> Self {
        let is_timeout = error.is_timeout();
        // The URL can have a secret in its path or query string.
        let cause = format!("{failed}: {}", error::chain(&error.without_url()));
        if is_timeout {
            Self::Timeout(cause)
        } else {
            Self::Failed(cause)
        }
    }
}

/// Lets handlers use `?` on a call.
impl From<CallError> for Error {
    fn from(error: CallError) -> Self {
        match error {
            CallError::Timeout(cause) => Self::UpstreamTimeout { cause },
            CallError::Failed(cause) => Self::UpstreamFailed { cause },
        }
    }
}
