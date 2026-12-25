//! The client span and the measurement of one attempt, with the names and attributes of
//! OpenTelemetry's HTTP conventions.

use std::{mem, time::Instant};

use opentelemetry::{
    Context, KeyValue,
    propagation::TextMapPropagator,
    trace::{Status, TraceContextExt},
};
use opentelemetry_http::HeaderInjector;
use opentelemetry_sdk::propagation::TraceContextPropagator;
use reqwest::{StatusCode, Url, Version, header::HeaderMap};
use tracing::Span;
use tracing_opentelemetry::OpenTelemetrySpanExt;

use crate::telemetry::{Metrics, cut_off, known_method, protocol_version};

/// The span of one attempt and its measurement. Dropping this ends the span and records the
/// attempt, as cancelled unless [`AttemptTelemetry::finish`] was called.
pub struct AttemptTelemetry {
    /// Kept, because the OpenTelemetry span ends when this closes.
    _span: Span,
    /// Has the span, which records nothing if telemetry is off.
    context: Context,
    /// What to measure the attempt with, when it started, and the labels that are known from the
    /// start. `None` if telemetry is off.
    measurement: Option<(Metrics, Instant, Vec<KeyValue>)>,
    /// The status of the response, once its headers have arrived.
    status: Option<StatusCode>,
    /// What the span and the metric share about the response.
    response_attributes: Vec<KeyValue>,
    /// The `error.type` of an attempt that got no whole response.
    failure: Option<&'static str>,
}

impl AttemptTelemetry {
    /// Starts a span below the current one, and the time of the attempt. `retry` is 0 for the
    /// first attempt.
    pub fn start(request: &reqwest::Request, retry: u32, metrics: Option<&Metrics>) -> Self {
        let span = tracing::info_span!("attempt", otel.kind = "client");
        let context = span.context();
        let method = known_method(request.method());
        let url = request.url();
        // What the span and the metric share. Without the path, which would give every order its
        // own time series.
        let mut shared = vec![
            KeyValue::new("http.request.method", method.unwrap_or("_OTHER")),
            // An IPv6 address has brackets in a URL, but not here.
            KeyValue::new(
                "server.address",
                url.host_str()
                    .unwrap_or_default()
                    .trim_matches(['[', ']'])
                    .to_owned(),
            ),
        ];
        if let Some(port) = url.port_or_known_default() {
            shared.push(KeyValue::new("server.port", i64::from(port)));
        }
        if context.span().is_recording() {
            let mut attributes = shared.clone();
            attributes.push(KeyValue::new("url.full", cut_off(&without_secrets(url))));
            if method.is_none() {
                let original = cut_off(request.method().as_str());
                attributes.push(KeyValue::new("http.request.method_original", original));
            }
            if retry > 0 {
                let retry = i64::from(retry);
                attributes.push(KeyValue::new("http.request.resend_count", retry));
            }
            context.span().update_name(method.unwrap_or("HTTP"));
            context.span().set_attributes(attributes);
        }
        let measurement = metrics.map(|metrics| (metrics.clone(), Instant::now(), shared));
        Self {
            _span: span,
            context,
            measurement,
            status: None,
            response_attributes: Vec::new(),
            failure: Some("cancelled"),
        }
    }

    /// Sets `traceparent` and `tracestate`, so that the upstream continues the trace below this
    /// span, with the same sampling decision. Does nothing if telemetry is off.
    pub fn add_trace_context(&self, headers: &mut HeaderMap) {
        if !self.context.span().span_context().is_valid() {
            return;
        }
        // One that the handler set would belong to another trace.
        headers.remove("tracestate");
        TraceContextPropagator::new().inject_context(&self.context, &mut HeaderInjector(headers));
        // The library sends it even if there is nothing to say.
        if headers
            .get("tracestate")
            .is_some_and(|state| state.is_empty())
        {
            headers.remove("tracestate");
        }
    }

    /// Records what the headers of the response say.
    pub fn record_response(&mut self, status: StatusCode, version: Version) {
        self.status = Some(status);
        let status = i64::from(status.as_u16());
        self.response_attributes = vec![KeyValue::new("http.response.status_code", status)];
        if let Some(version) = protocol_version(version) {
            let version = KeyValue::new("network.protocol.version", version);
            self.response_attributes.push(version);
        }
        let span = self.context.span();
        for attribute in &self.response_attributes {
            span.set_attribute(attribute.clone());
        }
    }

    /// Ends the attempt that got a whole response, or that failed with `failure` as its
    /// `error.type`.
    pub fn finish(mut self, failure: Option<&'static str>) {
        self.failure = failure;
    }
}

impl Drop for AttemptTelemetry {
    fn drop(&mut self) {
        let span = self.context.span();
        let status_error = self
            .status
            // Also above 599, which HTTP does not define. RFC 9110 has it treated like a 5xx.
            .filter(|status| status.as_u16() >= 400)
            .map(|status| status.as_str().to_owned());
        let mut outcome = mem::take(&mut self.response_attributes);
        if let Some(error) = self.failure.map(str::to_owned).or(status_error) {
            // Without a description, because the text of an error may hold secrets.
            span.set_status(Status::error(""));
            let error = KeyValue::new("error.type", error);
            span.set_attribute(error.clone());
            outcome.push(error);
        }
        span.end();
        if let Some((metrics, started, mut labels)) = self.measurement.take() {
            labels.extend(outcome);
            metrics.record_attempt(started.elapsed(), &labels);
        }
    }
}

/// The URL without its credentials, query string and fragment, which may hold secrets.
fn without_secrets(url: &Url) -> String {
    let mut url = url.clone();
    // Fail only for a URL without a host, which has no credentials.
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    url.into()
}
