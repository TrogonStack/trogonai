//! Host provider binding and saved authority contract.

#![allow(clippy::panic, clippy::unwrap_used)]

use async_trait::async_trait;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use trogonai_harness_contracts::provider::{
    BoundHostProvider, EventStream, HostProviderBinding, ProviderError, ProviderRequest, StreamProvider,
};
use trogonai_harness_types::{ContentHash, ModelId};

struct Unbound;
#[async_trait]
impl StreamProvider for Unbound {
    async fn stream(&self, _: ProviderRequest) -> Result<EventStream, ProviderError> {
        panic!("metadata must not invoke a model")
    }
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        panic!("metadata must not query models")
    }
}

struct Bound {
    queries: AtomicUsize,
}
#[async_trait]
impl StreamProvider for Bound {
    fn host_binding(&self) -> Option<HostProviderBinding> {
        self.queries.fetch_add(1, Ordering::SeqCst);
        Some(HostProviderBinding::new(ContentHash::of(b"admitted-metadata-service")))
    }
    async fn stream(&self, _: ProviderRequest) -> Result<EventStream, ProviderError> {
        panic!("metadata must not invoke a model")
    }
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        panic!("metadata must not query models")
    }
}

#[test]
fn old_provider_defaults_to_no_binding_and_never_claims_durable_support() {
    let provider: Arc<dyn StreamProvider> = Arc::new(Unbound);
    assert_eq!(provider.host_binding(), None);
    assert!(BoundHostProvider::capture(provider).is_none());
}

#[test]
fn bound_case_snapshots_metadata_once_and_retains_the_actual_admitted_callee() {
    let model = Arc::new(Bound {
        queries: AtomicUsize::new(0),
    });
    let actual: Arc<dyn StreamProvider> = model.clone();
    let bound = BoundHostProvider::capture(actual.clone()).unwrap();
    assert_eq!(model.queries.load(Ordering::SeqCst), 1);
    assert_eq!(
        bound.binding(),
        HostProviderBinding::new(ContentHash::of(b"admitted-metadata-service"))
    );
    assert!(Arc::ptr_eq(&actual, &bound.provider()));
    assert_eq!(model.queries.load(Ordering::SeqCst), 1);
}
