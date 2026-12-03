#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test reads variables the person or harness running it sets to locate artifacts or to opt in; a test binary has no injected environment"
    )
)]

use std::path::Path;

use super::*;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::{HostProviderBinding, ProviderId};
use trogonai_harness_wasmtime_host::host_provider_service::DurableProviderRegistration;
use trogonai_harness_wasmtime_host::{
    HostProviderLease, HostProviderService, LeaseGeneration, ProviderLeaseBinding, durable_bound_embed_linker,
};

pub(super) const ARTIFACT: &str = "trogonai-durable-bound-embed.wasm";

pub(super) fn controlled_registration_bytes() -> &'static [u8] {
    b"controlled durable host-provider registration v1"
}

pub(super) fn controlled_registration_binding() -> HostProviderBinding {
    HostProviderBinding::new(ContentHash::of(controlled_registration_bytes()))
}

pub(super) fn assert_captured_registration(authority: &trogonai_harness_session::TurnAuthority) {
    assert_eq!(authority.provider, ProviderId::Gateway);
    assert_eq!(authority.model, ModelId::new("rust/test1").unwrap());
    assert_eq!(
        authority.credential_source,
        Some(trogonai_harness_types::config::CredentialSource::HostManaged)
    );
    assert_eq!(
        authority.credential_identity,
        Some(trogonai_harness_types::CredentialAuthority::derive_host_provider(
            controlled_registration_binding()
        ))
    );
}

fn bound_component(path: &Path) -> &'static (wasmtime::Engine, Component) {
    static COMPONENT: OnceLock<(wasmtime::Engine, Component)> = OnceLock::new();
    COMPONENT.get_or_init(|| {
        assert_ne!(std::env::var(support::ALLOW_STALE_ENV).ok().as_deref(), Some("1"));
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3).unwrap();
        // The Cargo flow records the build task as a source input; a Bazel-built
        // component is hermetic and has no checkout to map.
        if !support::built_by_bazel(path) {
            let sources = support::component_source_inputs(root, ARTIFACT)
                .expect("official bound-world source provenance mapping is required");
            assert!(sources.contains_key("../.config/mise/tasks/harness/component-durable-bound-embed"));
        }
        let engine = engine().unwrap();
        let component = Component::from_file(&engine, path).unwrap();
        (engine, component)
    })
}

fn bound_provider_service(activity: Arc<Activity>, scope: StoreScope) -> Arc<HostProviderService> {
    let binding = controlled_registration_binding();
    Arc::new(
        HostProviderService::new(
            ProviderId::Gateway,
            Arc::new(Provider(activity)),
            HostProviderLease::new(ProviderLeaseBinding::new(
                ProviderId::Gateway,
                LeaseGeneration::new(1),
                None,
            )),
            Arc::new(FixedClock::new()),
        )
        .with_durable_registration(DurableProviderRegistration::new(
            binding,
            scope,
            ModelId::new("rust/test1").unwrap(),
        )),
    )
}

impl Harness {
    pub(super) async fn new_bound(
        registration: Option<(Arc<DurableJournalStore>, WorkerClaim)>,
        approval: bool,
        artifact: &Path,
    ) -> Self {
        let (engine, component) = bound_component(artifact);
        Self::new_bound_with(registration, approval, engine, component).await
    }

    pub(super) async fn new_bound_with(
        registration: Option<(Arc<DurableJournalStore>, WorkerClaim)>,
        approval: bool,
        engine: &wasmtime::Engine,
        component: &Component,
    ) -> Self {
        let activity = Arc::new(Activity::default());
        let scope = StoreScope::isolated(WorkspaceRoot::new("/workspace").unwrap());
        let host = HostState::with_policy(ToolHost {
            activity: activity.clone(),
            registration,
        })
        .with_store_scope(scope.clone())
        .with_available_capabilities([
            Capability::ConfigStore,
            Capability::SessionStore,
            Capability::PromptHistory,
            Capability::ResultStore,
            Capability::ToolCatalog,
            Capability::ToolCall,
            Capability::WorkspaceInfo,
        ])
        .with_provider_service(bound_provider_service(activity.clone(), scope.clone()));
        let mut store = store(engine, host);
        let instance = durable_embed::DurableEmbed::instantiate_async(
            &mut store,
            component,
            &durable_bound_embed_linker(engine).unwrap(),
        )
        .await
        .unwrap();
        Self {
            store,
            instance,
            activity,
            scope,
            events: None,
            tool_started: false,
            leave_permission_pending: approval,
        }
    }
}
