use std::sync::Arc;

use trogonai_harness_host::clock::Clock;

use trogonai_harness_types::ContentHash;

use super::*;
use crate::host_provider_service::{BoundProviderContext, ProviderBindingError};
use crate::json_object::object;
use crate::{HostProviderBackend, HostProviderLease, HostProviderService, durable_bound_embed_linker};

/// A bound guest compiled from the exact product bytes approved for this release.
pub struct ManagedComponent {
    component: Component,
    digest: ContentHash,
}

impl ManagedComponent {
    /// Pass the expected SHA-256 from the deployment's release registry.
    /// Hash and compile one immutable buffer to avoid reopening a changed file.
    pub fn compile(engine: &Engine, bytes: &[u8], expected: ContentHash) -> anyhow::Result<Self> {
        let digest = ContentHash::of(bytes);
        anyhow::ensure!(digest == expected, "managed guest differs from the approved release");
        let component = Component::from_binary(engine, bytes)?;
        let bound = component
            .component_type()
            .imports(engine)
            .any(|(name, _)| name == "trogonstack:trogonai-provider/host-provider-binding@0.1.0");
        anyhow::ensure!(bound, "managed guest requires the bound provider import");
        Ok(Self { component, digest })
    }

    /// Measurement to include in the supervisor's Ready evidence.
    #[must_use]
    pub fn digest(&self) -> ContentHash {
        self.digest
    }
}

/// One authorized text generation. The backend owns the model, turn identity
/// and credential release. The host owns the scope and the independent lease.
pub struct ManagedTurn {
    /// Backend bound to the recorded user message and pending generation.
    pub backend: Arc<dyn HostProviderBackend>,
    /// Host authority for this operation.
    pub lease: HostProviderLease,
    /// Time source for host lease checks.
    pub clock: Arc<dyn Clock>,
    /// Text already recorded in the authorized Session.
    pub prompt: String,
    /// Optional earlier cancellation deadline for the guest.
    pub max_duration: Option<Duration>,
}

impl ManagedTurn {
    fn bind(self, state: HostState, digest: ContentHash) -> Result<(HostState, HeadlessRun), ProviderBindingError> {
        let scope = state.store_scope.clone();
        let service = HostProviderService::managed(self.backend, scope.clone(), digest, self.lease, self.clock)?;
        let context = BoundProviderContext::new(scope, state.policy.clone());
        let model = service.managed_model(&context)?;
        let run = HeadlessRun {
            configuration: Some(
                object([
                    ("defaultModel", model.as_str().into()),
                    ("providerRequestProfile", "managed-user-text-v1".into()),
                ])
                .to_string()
                .into_bytes(),
            ),
            model: model.as_str().to_owned(),
            prompt: self.prompt,
            max_duration: self.max_duration,
            output: OutputFormat::Text,
        };
        Ok((state.with_provider_service(Arc::new(service)), run))
    }
}

/// Run a trusted, precompiled bound guest. The caller must reconcile the
/// Session outcome before retrying an interrupted or failed turn.
pub async fn run_managed_component(
    guest: &ManagedComponent,
    state: HostState,
    turn: ManagedTurn,
    out: &mut (dyn Write + Send),
    err: &mut (dyn Write + Send),
    stop: impl Future<Output = StopSignal> + Send,
) -> HeadlessExit {
    let component = &guest.component;
    let engine = component.engine();
    if state.provider.is_some() {
        return report_failure(
            OutputFormat::Text,
            "",
            HeadlessExit::Failed,
            "expected an unassigned provider",
            out,
            err,
        );
    }
    let (state, run) = match turn.bind(state, guest.digest) {
        Ok(bound) => bound,
        Err(_) => {
            return report_failure(
                OutputFormat::Text,
                "",
                HeadlessExit::Failed,
                "managed provider access denied",
                out,
                err,
            );
        }
    };
    run_linked(
        durable_bound_embed_linker(engine),
        component,
        state,
        run,
        out,
        err,
        stop,
    )
    .await
}
