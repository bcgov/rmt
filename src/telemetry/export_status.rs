//! Logs when exporting starts to fail and when it recovers, instead of every failed export.

use std::{
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use opentelemetry_sdk::{
    Resource,
    error::OTelSdkResult,
    metrics::{Temporality, data::ResourceMetrics, exporter::PushMetricExporter},
    trace::{SpanData, SpanExporter},
};

/// Whether exports are failing, for both signals together. Clones share the answer.
///
/// Nothing waits while another thread logs, so that a stalled stdout cannot delay a shutdown.
#[derive(Clone, Debug, Default)]
pub struct ExportStatus(Arc<State>);

#[derive(Debug, Default)]
struct State {
    failing: AtomicBool,
    flushing: AtomicBool,
    /// The first failure since the flush started.
    flush_failure: OnceLock<String>,
}

impl ExportStatus {
    /// From now on, failures are not logged: the flush reports them, in one line of its own.
    pub fn start_flush(&self) {
        self.0.flushing.store(true, Ordering::Release);
    }

    /// Why an export failed since [`ExportStatus::start_flush`], if one did.
    pub fn flush_failure(&self) -> Option<&str> {
        self.0.flush_failure.get().map(String::as_str)
    }

    fn record(&self, result: &OTelSdkResult, cause: &Cause) {
        let State {
            failing,
            flushing,
            flush_failure,
        } = &*self.0;
        let Err(error) = result else {
            if failing.swap(false, Ordering::AcqRel) {
                tracing::info!("telemetry export recovered");
            }
            return;
        };
        let error = || cause.take().unwrap_or_else(|| error.to_string());
        if flushing.load(Ordering::Acquire) {
            flush_failure.get_or_init(error);
        } else if !failing.swap(true, Ordering::AcqRel) {
            tracing::warn!(error = error(), "telemetry export failed");
        }
    }
}

/// Why the last request to the collector did not get a response. The library's own error only
/// says that there was a network error.
#[derive(Clone, Debug, Default)]
pub struct Cause(Arc<Mutex<Option<String>>>);

impl Cause {
    pub fn set(&self, error: &(dyn std::error::Error + 'static)) {
        let mut causes = error.to_string();
        let mut source = error.source();
        while let Some(cause) = source {
            causes.push_str(": ");
            causes.push_str(&cause.to_string());
            source = cause.source();
        }
        *self.lock() = Some(causes);
    }

    pub fn take(&self) -> Option<String> {
        self.lock().take()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        // Nothing can panic while it is held.
        self.0.lock().expect("the lock should not be poisoned")
    }
}

/// An exporter whose results go to an [`ExportStatus`].
#[derive(Debug)]
pub struct Watched<E> {
    pub exporter: E,
    pub status: ExportStatus,
    /// What the client of `exporter` writes to.
    pub cause: Cause,
}

impl<E: SpanExporter> SpanExporter for Watched<E> {
    async fn export(&self, batch: Vec<SpanData>) -> OTelSdkResult {
        let result = self.exporter.export(batch).await;
        self.status.record(&result, &self.cause);
        result
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.exporter.shutdown_with_timeout(timeout)
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.exporter.force_flush()
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.exporter.set_resource(resource);
    }
}

impl<E: PushMetricExporter> PushMetricExporter for Watched<E> {
    async fn export(&self, metrics: &ResourceMetrics) -> OTelSdkResult {
        let result = self.exporter.export(metrics).await;
        self.status.record(&result, &self.cause);
        result
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.exporter.force_flush()
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.exporter.shutdown_with_timeout(timeout)
    }

    fn temporality(&self) -> Temporality {
        self.exporter.temporality()
    }
}
