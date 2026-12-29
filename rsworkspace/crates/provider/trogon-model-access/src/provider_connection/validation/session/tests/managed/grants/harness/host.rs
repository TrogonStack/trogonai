use std::sync::Arc;

use futures_util::StreamExt;
use trogonai_harness_contracts::provider::{ProviderError, StreamEvent};
use trogonai_harness_gateway::HostProviderBackend;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_session::layout::WorkspaceRoot;
use trogonai_harness_types::{ContentHash, HostProviderBinding, ModelId, ProviderId};
use trogonai_harness_wasmtime_host::{
    Capability, HostProviderLease, HostProviderService, HostState, LeaseGeneration, NativeHostPolicy,
    ProviderLeaseBinding, StoreScope,
    headless::{HeadlessExit, ManagedComponent, ManagedTurn, StopSignal, run_managed_component},
    host_provider_service::{BoundProviderContext, DurableProviderRegistration, ProviderBindingError},
};

use super::prompt;

pub(in crate::provider_connection::validation::session::tests::managed) fn lease() -> HostProviderLease {
    HostProviderLease::new(ProviderLeaseBinding::new(
        ProviderId::Gateway,
        LeaseGeneration::new(1),
        None,
    ))
}

pub(in crate::provider_connection::validation::session::tests::managed) async fn deliver(
    backend: Arc<dyn HostProviderBackend>,
    guest: Option<&ManagedComponent>,
    lease: HostProviderLease,
    scenario: &str,
    interrupt: &tokio::sync::Notify,
) {
    let model = backend.managed_registration().unwrap().unwrap().model;
    let prompt = || prompt(model.clone());
    let scope = StoreScope::isolated(WorkspaceRoot::new("/workspace").unwrap());
    let clock = Arc::new(FixedClock::new());
    let product = guest.map_or_else(|| ContentHash::of(b"product"), ManagedComponent::digest);
    let install = |measurement| {
        HostProviderService::managed(
            backend.clone(),
            scope.clone(),
            measurement,
            lease.clone(),
            clock.clone(),
        )
    };
    assert!(matches!(
        install(ContentHash::of(b"other release")),
        Err(ProviderBindingError::BindingMismatch)
    ));
    let service = Arc::new(install(product).unwrap());
    let context = BoundProviderContext::new(scope.clone(), Arc::new(NativeHostPolicy::default()));
    let binding = service.current_binding(&context).unwrap().unwrap();
    let manual = || HostProviderService::new(ProviderId::Gateway, backend.clone(), lease.clone(), clock.clone());
    assert!(matches!(
        manual().current_binding(&context),
        Err(ProviderBindingError::MissingRegistration)
    ));
    let mismatch = manual().with_durable_registration(DurableProviderRegistration::new(
        HostProviderBinding::new(ContentHash::of(b"another host operation")),
        scope.clone(),
        prompt().model,
    ));
    assert!(matches!(
        mismatch.current_binding(&context),
        Err(ProviderBindingError::BindingMismatch)
    ));
    let mismatch = manual().with_durable_registration(DurableProviderRegistration::new(
        binding,
        scope.clone(),
        ModelId::new("openai/other").unwrap(),
    ));
    assert!(matches!(
        mismatch.current_binding(&context),
        Err(ProviderBindingError::ModelDenied)
    ));
    let unmeasured =
        manual().with_durable_registration(DurableProviderRegistration::new(binding, scope.clone(), prompt().model));
    assert!(matches!(
        unmeasured.current_binding(&context),
        Err(ProviderBindingError::BindingMismatch)
    ));
    let other = BoundProviderContext::new(scope.new_session(), Arc::new(NativeHostPolicy::default()));
    assert!(matches!(
        service.stream_bound(&other, binding, prompt()).await,
        Err(ProviderBindingError::ScopeMismatch)
    ));
    assert!(matches!(
        service.stream(prompt()).await,
        Err(ProviderError::Unauthorized(_))
    ));
    if let Some(component) = guest {
        let state = HostState::with_policy(NativeHostPolicy::default())
            .with_store_scope(scope)
            .with_available_capabilities([
                Capability::ConfigStore,
                Capability::SessionStore,
                Capability::PromptHistory,
                Capability::ResultStore,
                Capability::ToolCatalog,
                Capability::WorkspaceInfo,
            ]);
        let turn = ManagedTurn {
            backend,
            lease,
            clock,
            prompt: "hello".into(),
            max_duration: Some(std::time::Duration::from_secs(12)),
        };
        let mut out = Vec::new();
        let mut err = Vec::new();
        let stop = async {
            interrupt.notified().await;
            StopSignal::Interrupt
        };
        let exit = run_managed_component(component, state, turn, &mut out, &mut err, stop).await;
        if scenario != "host" {
            let expected = if scenario == "host-interrupt" {
                HeadlessExit::Interrupted
            } else {
                HeadlessExit::Failed
            };
            assert_eq!(exit, expected);
            assert!(out.is_empty());
            return;
        }
        assert_eq!(exit, HeadlessExit::Success, "{}", String::from_utf8_lossy(&err));
        assert_eq!(out, b"hi\n");
        assert!(err.is_empty());
    } else {
        let opened = service.stream_bound(&context, binding, prompt()).await;
        if scenario == "host-withdraw" {
            assert!(matches!(
                opened,
                Err(ProviderBindingError::Provider(ProviderError::OutcomeUnknown(_)))
            ));
            return;
        }
        let mut events = opened.unwrap();
        let first = events.next().await;
        if scenario == "oauth-stream" {
            assert!(matches!(first, Some(Ok(StreamEvent::Content(text))) if text == "h"));
            assert!(matches!(events.next().await, Some(Ok(StreamEvent::Content(text))) if text == "i"));
        } else {
            assert!(matches!(first, Some(Ok(StreamEvent::Content(text))) if text == "hi"));
        }
        assert!(matches!(events.next().await, Some(Ok(StreamEvent::Finished(_)))));
        assert!(events.next().await.is_none());
    }
}
