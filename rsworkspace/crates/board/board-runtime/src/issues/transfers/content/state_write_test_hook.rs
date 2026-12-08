use crate::aggregate::Aggregate;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use trogon_decider_runtime::{
    AppendFailure, AppendStreamRequest, AppendStreamResponse, ReadStreamRequest, ReadStreamResponse, StreamAppend,
    StreamRead,
};

use tokio::sync::{Barrier, Semaphore, mpsc};

pub(super) struct Hook {
    pub(super) issue: String,
    pub(super) observed: Barrier,
    pub(super) release: Semaphore,
    pub(super) arrived: mpsc::UnboundedSender<()>,
}

static HOOK: Mutex<Option<Arc<Hook>>> = Mutex::new(None);

pub(super) fn set(hook: Option<Arc<Hook>>) {
    *HOOK.lock().unwrap() = hook;
}

pub(super) fn get() -> Option<Arc<Hook>> {
    HOOK.lock().unwrap().clone()
}

pub(super) struct Observed {
    inner: Aggregate,
    hook: Option<Arc<Hook>>,
    seen: AtomicBool,
}

impl Observed {
    pub(super) fn new(inner: Aggregate, issue: &str, staging: bool) -> Self {
        Self {
            inner,
            hook: get().filter(|hook| staging && hook.issue == issue),
            seen: AtomicBool::new(false),
        }
    }
}

impl StreamRead<str> for Observed {
    type Error = <Aggregate as StreamRead<str>>::Error;
    async fn read_stream(&self, request: ReadStreamRequest<'_, str>) -> Result<ReadStreamResponse, Self::Error> {
        self.read_stream_bounded(request, u64::MAX).await
    }
    async fn read_stream_bounded(
        &self,
        request: ReadStreamRequest<'_, str>,
        limit: u64,
    ) -> Result<ReadStreamResponse, Self::Error> {
        let state = self.inner.read_stream_bounded(request, limit).await?;
        if let Some(hook) = &self.hook
            && !self.seen.swap(true, Ordering::AcqRel)
        {
            hook.arrived.send(()).unwrap();
            hook.observed.wait().await;
            hook.release.acquire().await.unwrap().forget();
        }
        Ok(state)
    }
}
impl StreamAppend<str> for Observed {
    type Error = <Aggregate as StreamAppend<str>>::Error;
    async fn append_stream(&self, request: AppendStreamRequest<'_, str>) -> Result<AppendStreamResponse, Self::Error> {
        self.inner.append_stream(request).await
    }
    fn classify_append_failure(&self, error: &Self::Error) -> AppendFailure {
        self.inner.classify_append_failure(error)
    }
}
