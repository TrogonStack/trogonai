//! Process-wide HTTP capture selected explicitly at CLI startup.

mod constants;

use std::io;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use constants::CAPTURE;
use trogonai_harness_host::http::ResponseCompletion;
use trogonai_harness_host::{HttpError, HttpRequest, HttpResponse, HttpTransport};
use trogonai_harness_host_native::{HttpPool, HttpRecorder, NativeHttpTransport, RecordingHttpTransport};

/// Creates the private recording selected by `TROGONAI_AGENT_HTTP_CAPTURE`, if set.
/// Call before constructing transports or dispatching any command.
pub fn initialize_capture() -> io::Result<()> {
    if CAPTURE.get().is_some() {
        return Ok(());
    }
    #[cfg_attr(
        dylint_lib = "trogon_dylint_lints",
        allow(
            std_env_access,
            reason = "the capture recording path is process-level configuration read once at startup, before any injected environment exists, and it must carry non-Unicode paths unchanged"
        )
    )]
    let recorder = std::env::var_os("TROGONAI_AGENT_HTTP_CAPTURE")
        .map(HttpRecorder::create)
        .transpose()?;
    CAPTURE
        .set(recorder)
        .map_err(|_| io::Error::other("HTTP capture already initialized"))
}

/// Flushes observations before process exit and reports capture failures.
pub fn flush_capture() -> io::Result<()> {
    match CAPTURE.get().and_then(Option::as_ref) {
        Some(recorder) => recorder.flush(),
        None => Ok(()),
    }
}

/// Native HTTP with the opt-in recorder installed at the CLI composition root.
#[derive(Clone, Debug)]
pub struct ObservedHttpTransport {
    inner: NativeHttpTransport,
}

impl Default for ObservedHttpTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl ObservedHttpTransport {
    /// Native transport using the capture selected during CLI startup.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            inner: NativeHttpTransport::new(),
        }
    }

    /// Keeps the existing gateway connection pool under the observation layer.
    #[must_use]
    pub fn with_pool(pool: Arc<HttpPool>) -> Self {
        Self {
            inner: NativeHttpTransport::with_pool(pool),
        }
    }

    /// Keeps the caller's native request timeout under the observation layer.
    #[must_use]
    pub fn with_timeout(timeout: Duration) -> Self {
        Self {
            inner: NativeHttpTransport::with_timeout(timeout),
        }
    }
}

#[async_trait]
impl HttpTransport for ObservedHttpTransport {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.send_with_completion(request, ResponseCompletion::default()).await
    }

    async fn send_with_completion(
        &self,
        request: HttpRequest,
        completion: ResponseCompletion,
    ) -> Result<HttpResponse, HttpError> {
        if let Some(recorder) = CAPTURE.get().and_then(Option::as_ref) {
            RecordingHttpTransport::new(Arc::new(self.inner.clone()), recorder.clone())
                .send_with_completion(request, completion)
                .await
        } else {
            self.inner.send_with_completion(request, completion).await
        }
    }
}
