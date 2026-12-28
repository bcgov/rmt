//! Calls other services over HTTP. See "HTTP client" in `README.md`.

mod attempt_telemetry;

use std::{
    io, iter,
    time::{Duration, SystemTime},
};

use axum::body::Bytes;
use percent_encoding::percent_decode_str;
use reqwest::{
    Method, StatusCode, Url,
    header::{self, HeaderMap, HeaderName, HeaderValue},
    redirect, retry,
};
use tokio::time::{Instant, sleep, timeout};

use crate::{
    error::{self, Error},
    logging,
    request_log::X_CORRELATION_ID,
    telemetry::Metrics,
};

use attempt_telemetry::AttemptTelemetry;

/// The longest wait before the first retry. It doubles for each later one.
const FIRST_WAIT_CAP: Duration = Duration::from_millis(100);
/// The longest wait before any retry.
const MAX_WAIT_CAP: Duration = Duration::from_secs(1);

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
    /// The most attempts that a call makes, including the first. 1 turns retries off. See
    /// "Attempt" in `GLOSSARY.md`.
    pub attempts: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connection_timeout: Duration::from_secs(1),
            attempt_timeout: Duration::from_secs(2),
            call_timeout: Duration::from_secs(7),
            response_body: 1024 * 1024,
            attempts: 3,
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
    context_headers: bool,
    metrics: Option<Metrics>,
}

impl Client {
    /// `metrics` measures each attempt. It is `None` if telemetry is off.
    ///
    /// Panics if the system has no trusted certificates, even if the upstream uses `http://`.
    pub fn new(limits: Limits, metrics: Option<Metrics>) -> Self {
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
        Self {
            http,
            limits,
            context_headers: true,
            metrics,
        }
    }

    /// Stops sending `X-Correlation-ID`, `traceparent` and `tracestate`, such as to a third party
    /// that should not see internal IDs. Calls still have their spans.
    pub fn without_context_headers(mut self) -> Self {
        self.context_headers = false;
        self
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
            context_headers: self.context_headers,
            metrics: self.metrics.clone(),
            safe_to_repeat: false,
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
    context_headers: bool,
    metrics: Option<Metrics>,
    safe_to_repeat: bool,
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

    /// Lets a `POST`, `PATCH` or other method that is not repeated by default be retried. Only for
    /// a request whose effect cannot happen twice, such as one with an idempotency key that the
    /// upstream checks.
    pub fn safe_to_repeat(mut self) -> Self {
        self.safe_to_repeat = true;
        self
    }

    /// Makes the call, and reads the whole response. Any status is a success here: see
    /// [`Response::require_success`].
    pub async fn send(self) -> Result<Response, CallError> {
        let Self {
            http,
            readable_credentials,
            limits,
            context_headers,
            metrics,
            safe_to_repeat,
        } = self;
        let (client, request) = http.build_split();
        let mut request =
            request.map_err(|error| CallError::from_library("a call failed", error))?;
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

        if context_headers && let Some(id) = logging::current_correlation_id() {
            let id = HeaderValue::from_str(&id)
                .expect("a correlation ID should contain only characters allowed in a header");
            request.headers_mut().insert(X_CORRELATION_ID, id);
        }

        let limits = if safe_to_repeat || is_repeatable(request.method()) {
            limits
        } else {
            Limits {
                attempts: 1,
                ..limits
            }
        };
        let mut log = RetryLog {
            upstream: &upstream,
            progress: Progress {
                started: Instant::now(),
                attempts: 1,
                current: None,
            },
            outcome: None,
        };
        let calling = attempts(
            &client,
            &request,
            limits,
            context_headers,
            metrics.as_ref(),
            &failed,
            &mut log.progress,
        );
        let result = timeout(limits.call_timeout, calling)
            .await
            .unwrap_or_else(|_| Err(Failure::timed_out(&failed, "the call")));
        // Only the call timeout leaves an attempt in progress.
        if let Some(attempt) = log.progress.current.take() {
            attempt.finish(result.as_ref().err().map(|failure| failure.error_type));
        }
        log.outcome = Some(match &result {
            Ok((status, ..)) => Ok(*status),
            Err(failure) => Err(failure.error.cause().to_owned()),
        });
        drop(log);
        let (status, headers, body) = result.map_err(|failure| failure.error)?;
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

/// The longest wait before a retry. `retry` is 1 for the first.
fn wait_cap(retry: u32) -> Duration {
    FIRST_WAIT_CAP
        .saturating_mul(2_u32.saturating_pow(retry - 1))
        .min(MAX_WAIT_CAP)
}

/// Random, so that the clients of a struggling upstream do not all retry at once.
fn random_wait(retry: u32) -> Duration {
    rand::random_range(Duration::ZERO..=wait_cap(retry))
}

/// How long an upstream asks to be left alone.
#[derive(Clone, Copy)]
enum RetryAfter {
    Delay(Duration),
    /// Kept as it is until the wait starts, because the body can take a while to arrive.
    Date(SystemTime),
}

impl RetryAfter {
    /// Nothing if the upstream does not ask, or not in a valid way. Two values are not valid,
    /// because nothing says which of them it means.
    fn of(headers: &HeaderMap) -> Option<Self> {
        let mut values = headers.get_all(header::RETRY_AFTER).iter();
        let value = values.next()?.to_str().ok()?;
        if values.next().is_some() {
            return None;
        }
        if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
            // Only a number that is too large fails to parse.
            let seconds = value.parse().unwrap_or(u64::MAX);
            return Some(Self::Delay(Duration::from_secs(seconds)));
        }
        httpdate::parse_http_date(value).ok().map(Self::Date)
    }

    /// How long to wait from now.
    fn wait(self) -> Duration {
        match self {
            Self::Delay(delay) => delay,
            // Zero for a date in the past.
            Self::Date(date) => date.duration_since(SystemTime::now()).unwrap_or_default(),
        }
    }
}

/// Why an attempt or a call got no response.
struct Failure {
    error: CallError,
    /// Whether another attempt may get a response.
    transient: bool,
    /// The `error.type` in the span and the metric of the attempt.
    error_type: &'static str,
}

impl Failure {
    /// `what` is the part of the call whose time limit expired.
    fn timed_out(failed: &str, what: &str) -> Self {
        Self {
            error: CallError::Timeout(format!("{failed}: {what} timed out")),
            transient: true,
            error_type: "timeout",
        }
    }
}

/// Whether sending a request twice has the same effect as sending it once. `TRACE` does too, but
/// it has no use here.
fn is_repeatable(method: &Method) -> bool {
    [
        Method::GET,
        Method::HEAD,
        Method::OPTIONS,
        Method::PUT,
        Method::DELETE,
    ]
    .contains(method)
}

/// Whether another attempt may succeed. A request that cannot be built, a certificate that is not
/// trusted and a response that is not HTTP would fail in the same way again. Anything else is taken
/// to be a connection that failed or was lost.
fn is_transient_error(error: &reqwest::Error) -> bool {
    !error.is_builder()
        && !causes(error).any(|cause| {
            cause
                .downcast_ref::<hyper::Error>()
                .is_some_and(hyper::Error::is_parse)
                || cause
                    .downcast_ref::<io::Error>()
                    .is_some_and(is_broken_framing)
                || matches!(
                    cause.downcast_ref::<rustls::Error>(),
                    Some(
                        rustls::Error::InvalidCertificate(_)
                            | rustls::Error::NoCertificatesPresented
                            | rustls::Error::InvalidCertRevocationList(_)
                    )
                )
        })
}

/// Whether the library could not make sense of the framing of a body, which it reports as an I/O
/// error. TLS reports its own errors in the same way, and those are not about framing.
fn is_broken_framing(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput
    ) && !error
        .get_ref()
        .is_some_and(|wrapped| wrapped.is::<rustls::Error>())
}

/// An error and everything that caused it, including what an I/O error wraps, which its `source`
/// leaves out.
fn causes<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> impl Iterator<Item = &'a (dyn std::error::Error + 'static)> {
    iter::successors(Some(error), |cause| {
        match cause
            .downcast_ref::<io::Error>()
            .and_then(io::Error::get_ref)
        {
            Some(wrapped) => Some(wrapped),
            None => cause.source(),
        }
    })
}

/// Whether another attempt may get a different status.
fn is_transient_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::TOO_MANY_REQUESTS
            | StatusCode::BAD_GATEWAY
            | StatusCode::SERVICE_UNAVAILABLE
            | StatusCode::GATEWAY_TIMEOUT
    )
}

/// How far a call has got, kept outside [`attempts`] for when its future is dropped.
struct Progress {
    /// When the call started.
    started: Instant,
    /// The attempts so far, including one in progress.
    attempts: u32,
    /// The telemetry of the attempt in progress.
    current: Option<AttemptTelemetry>,
}

/// Makes the attempts of a call, and returns how the last one ended.
async fn attempts(
    client: &reqwest::Client,
    request: &reqwest::Request,
    limits: Limits,
    context_headers: bool,
    metrics: Option<&Metrics>,
    failed: &str,
    progress: &mut Progress,
) -> Result<(StatusCode, HeaderMap, Bytes), Failure> {
    loop {
        let mut request = request
            .try_clone()
            .expect("a body of bytes can be sent again");
        // Kept apart from the result, because the body that follows the header can be lost.
        let mut asked_for: Option<RetryAfter> = None;
        let retry = progress.attempts - 1;
        let telemetry = progress
            .current
            .insert(AttemptTelemetry::start(&request, retry, metrics));
        if context_headers {
            telemetry.add_trace_context(request.headers_mut());
        }
        let attempt = attempt(
            client,
            request,
            limits.response_body,
            failed,
            &mut asked_for,
            telemetry,
        );
        let result = timeout(limits.attempt_timeout, attempt)
            .await
            .unwrap_or_else(|_| Err(Failure::timed_out(failed, "the attempt")));
        if let Some(telemetry) = progress.current.take() {
            telemetry.finish(result.as_ref().err().map(|failure| failure.error_type));
        }
        let transient = match &result {
            Ok((status, ..)) => is_transient_status(*status),
            Err(failure) => failure.transient,
        };
        if !transient || progress.attempts >= limits.attempts {
            return result;
        }
        let asked_for = asked_for.map_or(Duration::ZERO, RetryAfter::wait);
        let wait = random_wait(progress.attempts).max(asked_for);
        // An attempt that the wait leaves no time for would only replace this result.
        if wait
            >= limits
                .call_timeout
                .saturating_sub(progress.started.elapsed())
        {
            return result;
        }
        sleep(wait).await;
        // A busy service can wake up long after the wait should have ended.
        if progress.started.elapsed() >= limits.call_timeout {
            return result;
        }
        progress.attempts += 1;
    }
}

/// Logs how a call that needed a retry ended. It does so when dropped, so that a call that is
/// cancelled, such as by the request timeout, is logged too.
struct RetryLog<'a> {
    upstream: &'a str,
    progress: Progress,
    /// The status of the last response or the cause of the failure. Nothing until the call ends.
    outcome: Option<Result<StatusCode, String>>,
}

impl Drop for RetryLog<'_> {
    fn drop(&mut self) {
        if self.progress.attempts == 1 {
            return;
        }
        let (status, error) = match &self.outcome {
            Some(Ok(status)) => (Some(status.as_u16()), None),
            Some(Err(cause)) => (None, Some(cause.as_str())),
            None => (None, Some("the call was cancelled")),
        };
        tracing::warn!(
            upstream = self.upstream,
            attempts = self.progress.attempts,
            http_response_status_code = status,
            error,
            "upstream call retried"
        );
    }
}

async fn attempt(
    client: &reqwest::Client,
    request: reqwest::Request,
    body_limit: usize,
    failed: &str,
    asked_for: &mut Option<RetryAfter>,
    telemetry: &mut AttemptTelemetry,
) -> Result<(StatusCode, HeaderMap, Bytes), Failure> {
    let library_error = |error: reqwest::Error| {
        let transient = is_transient_error(&error);
        let error_type = if error.is_timeout() {
            "timeout"
        } else if transient {
            "connection_error"
        } else {
            "_OTHER"
        };
        Failure {
            error: CallError::from_library(failed, error),
            transient,
            error_type,
        }
    };
    let too_large = || Failure {
        error: CallError::Failed(format!(
            "{failed}: the response body is over the limit of {body_limit} bytes"
        )),
        transient: false,
        error_type: "response_body_too_large",
    };

    let mut response = client.execute(request).await.map_err(library_error)?;
    telemetry.record_response(response.status(), response.version());
    *asked_for = RetryAfter::of(response.headers());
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
    fn cause(&self) -> &str {
        match self {
            Self::Timeout(cause) | Self::Failed(cause) => cause,
        }
    }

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

/// The waits are random, so these test the calculation directly. Calls are tested in `main.rs`.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cap_of_a_wait_doubles_from_100_ms_up_to_1_second() {
        for (retry, millis) in [
            (1, 100),
            (2, 200),
            (3, 400),
            (4, 800),
            (5, 1000),
            (6, 1000),
            (u32::MAX, 1000),
        ] {
            assert_eq!(wait_cap(retry), Duration::from_millis(millis), "{retry}");
        }
    }

    #[test]
    fn a_wait_is_random_from_zero_up_to_its_cap() {
        for (retry, cap) in [(1, 100), (5, 1000)] {
            let cap = Duration::from_millis(cap);
            let waits: Vec<_> = (0..1000).map(|_| random_wait(retry)).collect();

            assert!(waits.iter().all(|wait| *wait <= cap), "{retry}");
            // Spread over the whole range. 1000 waits that miss a fifth of it are not random.
            assert!(waits.iter().any(|wait| *wait < cap / 5), "{retry}");
            assert!(waits.iter().any(|wait| *wait > cap * 4 / 5), "{retry}");
        }
    }
}
