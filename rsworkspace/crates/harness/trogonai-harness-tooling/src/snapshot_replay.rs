//! Starting one command in a clean shell that replays a captured login shell.
//!
//! The replayed shell prints a start marker on both of its output streams the
//! moment it hands control to the command. Everything before the marker is the
//! replay talking and belongs to nobody's output; everything after it is the
//! command's, byte for byte. Whether the standard output marker was seen is
//! the proof that decides a fallback: a command whose shell never got that far
//! never started, so running it again with full startup runs it once.

use std::collections::BTreeMap;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};

use async_trait::async_trait;
use futures_util::Stream;
use trogonai_harness_host::{
    ParentEnvironment, Pipeline, PipelineEvent, PipelineEvents, PipelineSpawn, PipelineStream, ProcessError,
};
use trogonai_harness_permissions::shell_snapshot::CommandStartMarker;

mod constants;
use constants::MAX_HELD_BYTES;

/// A spawn that starts each stage with only the captured environment, and
/// hands on what it writes from the start marker on.
pub(crate) struct ReplaySpawn<'a> {
    inner: &'a dyn PipelineSpawn,
    environment: BTreeMap<String, String>,
    marker: Vec<u8>,
    started: Arc<AtomicBool>,
}

impl<'a> ReplaySpawn<'a> {
    pub(crate) fn new(
        inner: &'a dyn PipelineSpawn,
        environment: &BTreeMap<String, String>,
        marker: &CommandStartMarker,
    ) -> Self {
        Self {
            inner,
            environment: environment.clone(),
            marker: marker.as_bytes().to_vec(),
            started: Arc::new(AtomicBool::new(false)),
        }
    }

    /// Whether the shell reached the command.
    pub(crate) fn command_started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }
}

#[async_trait]
impl PipelineSpawn for ReplaySpawn<'_> {
    async fn start(&self, mut pipeline: Pipeline) -> Result<PipelineEvents, ProcessError> {
        for stage in &mut pipeline.stages {
            let mut environment = self.environment.clone();
            environment.append(&mut stage.env);
            stage.env = environment;
            stage.parent_environment = ParentEnvironment::Cleared;
        }
        let events = self.inner.start(pipeline).await?;
        Ok(Box::pin(Filtered {
            events,
            marker: self.marker.clone(),
            stdout: StartGate::default(),
            stderr: StartGate::default(),
            started: Arc::clone(&self.started),
        }))
    }
}

#[derive(Default)]
struct StartGate {
    open: bool,
    held: Vec<u8>,
}

impl StartGate {
    /// What of `bytes` belongs to the command, and whether the marker was just
    /// found.
    fn admit(&mut self, bytes: Vec<u8>, marker: &[u8]) -> (Vec<u8>, bool) {
        if self.open {
            return (bytes, false);
        }
        self.held.extend_from_slice(&bytes);
        if let Some(at) = self.held.windows(marker.len()).position(|window| window == marker) {
            self.open = true;
            let rest = self.held.split_off(at + marker.len());
            self.held = Vec::new();
            return (rest, true);
        }
        if self.held.len() > MAX_HELD_BYTES {
            let keep = marker.len().saturating_sub(1);
            let forget = self.held.len() - keep;
            self.held.drain(..forget);
        }
        (Vec::new(), false)
    }
}

struct Filtered {
    events: PipelineEvents,
    marker: Vec<u8>,
    stdout: StartGate,
    stderr: StartGate,
    started: Arc<AtomicBool>,
}

impl Stream for Filtered {
    type Item = Result<PipelineEvent, ProcessError>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            let event = match self.events.as_mut().poll_next(context) {
                Poll::Ready(Some(Ok(event))) => event,
                other => return other,
            };
            let PipelineEvent::Wrote { stage, stream, bytes } = event else {
                return Poll::Ready(Some(Ok(event)));
            };
            let this = &mut *self;
            let (kept, opened) = match stream {
                PipelineStream::Stdout => this.stdout.admit(bytes, &this.marker),
                PipelineStream::Stderr => this.stderr.admit(bytes, &this.marker),
            };
            if opened && stream == PipelineStream::Stdout {
                this.started.store(true, Ordering::Release);
            }
            if !kept.is_empty() {
                return Poll::Ready(Some(Ok(PipelineEvent::Wrote {
                    stage,
                    stream,
                    bytes: kept,
                })));
            }
        }
    }
}

#[cfg(test)]
mod tests;
