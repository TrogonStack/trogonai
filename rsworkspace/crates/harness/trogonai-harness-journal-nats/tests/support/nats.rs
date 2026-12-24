//! A NATS server in a container, its journal stream, and store handles on it.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::future::Future;
use std::sync::Arc;

use async_nats::jetstream;
use tokio::runtime::Runtime;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_journal_nats::{
    JetStreamJournalStore, JournalStreamConfig, JournalStreamName, JournalSubjectPrefix,
};

pub fn config(stream: &str, prefix: &str) -> JournalStreamConfig {
    JournalStreamConfig::new(
        JournalStreamName::new(stream).unwrap(),
        JournalSubjectPrefix::new(prefix).unwrap(),
    )
}

/// The incarnation every fixture starts on.
pub fn incarnation() -> JournalStreamConfig {
    config("JOURNALS_I1", "journals.i1")
}

/// A server, a runtime the stores run on, and the clock their claims read.
///
/// Tests drive the stores from any executor; the stores do their work on
/// this runtime, as a host's would.
pub struct Nats {
    runtime: Option<Runtime>,
    server: Option<JetStreamTestServer>,
    context: jetstream::Context,
    clock: Arc<FixedClock>,
}

impl Nats {
    pub fn start() -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        let clock = Arc::new(FixedClock::new());
        let (server, context) = runtime.block_on(async {
            let server = JetStreamTestServer::start().await;
            let context = server.jetstream().await;
            JetStreamJournalStore::create(context.clone(), incarnation(), 1, clock.clone())
                .await
                .unwrap();
            (server, context)
        });
        Self {
            runtime: Some(runtime),
            server: Some(server),
            context,
            clock,
        }
    }

    /// An independently opened store handle, as a restarted host would open.
    pub fn store(&self) -> JetStreamJournalStore {
        self.block_on(JetStreamJournalStore::open(
            self.context.clone(),
            incarnation(),
            self.clock.clone(),
        ))
        .unwrap()
    }

    pub fn clock(&self) -> Arc<FixedClock> {
        self.clock.clone()
    }

    pub fn context(&self) -> jetstream::Context {
        self.context.clone()
    }

    /// Starts `future` on the stores' runtime.
    pub fn spawn<F>(&self, future: F) -> tokio::task::JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.runtime.as_ref().unwrap().spawn(future)
    }

    /// Runs `future` on the stores' runtime.
    pub fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.runtime.as_ref().unwrap().block_on(future)
    }
}

impl Drop for Nats {
    fn drop(&mut self) {
        let server = self.server.take();
        if let Some(runtime) = self.runtime.take() {
            runtime.block_on(async move { drop(server) });
        }
    }
}
