use std::sync::Arc;

use trogon_sandbox_contract::{GuestArchitecture, GuestExecutionMode, GuestOs, GuestTarget};

use super::*;

/// The container providers whose workers advertise a guest.
const CONTAINER_PROVIDERS: [ProviderKind; 2] = [ProviderKind::LocalDocker, ProviderKind::K8sMicroVm];
const ARM64: GuestTarget = GuestTarget {
    os: GuestOs::Linux,
    architecture: GuestArchitecture::Arm64,
    execution_mode: None,
    accelerator: None,
};

/// A registry with one worker per entry, each named after what it advertises.
async fn workers(
    provider: ProviderKind,
    advertised: &[(&str, Option<GuestArchitecture>)],
) -> Result<Arc<InMemoryWorkerRegistry>, Box<dyn std::error::Error>> {
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    for (worker_id, architecture) in advertised {
        let mut beat = hb(worker_id, provider, 0, 4, Duration::ZERO)?;
        beat.profile.provider = provider;
        beat.profile.placement.guest = architecture.map(GuestRuntime::native_linux);
        beat.dispatch_protocol = WorkerDispatchProtocol::TargetedV1;
        beat.supports_lease_epoch = CapabilitySupport::Supported;
        registry.inject(beat).await;
    }
    Ok(registry)
}

async fn picked_worker(
    registry: &InMemoryWorkerRegistry,
    provider: ProviderKind,
    guest: GuestTarget,
) -> Result<Option<String>, ProviderSelectionError> {
    let constraints = WorkerSelectionConstraints {
        guest: Some(guest),
        ..Default::default()
    };
    let selection = select_provider_with_constraints(registry, &[provider], None, None, constraints).await?;
    Ok(selection.worker_id.map(|worker| worker.as_str().to_owned()))
}

#[tokio::test]
async fn an_arm64_lease_goes_to_the_arm64_container_worker() -> Result<(), Box<dyn std::error::Error>> {
    for provider in CONTAINER_PROVIDERS {
        let mixed = [
            ("a-amd64", Some(GuestArchitecture::Amd64)),
            ("b-arm64", Some(GuestArchitecture::Arm64)),
            ("c-unstated", None),
        ];
        let registry = workers(provider, &mixed).await?;
        let picked = picked_worker(&registry, provider, ARM64)
            .await
            .map_err(|error| format!("{provider:?}: {error:?}"))?;
        assert_eq!(picked.as_deref(), Some("b-arm64"), "{provider:?}");

        let registry = workers(provider, &[mixed[0], mixed[2]]).await?;
        let picked = picked_worker(&registry, provider, ARM64).await;
        assert!(
            matches!(picked, Err(ProviderSelectionError::NoProviderAvailable)),
            "{provider:?} placed an arm64 lease on {picked:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn an_emulated_lease_is_not_placed_on_a_native_container_worker() -> Result<(), Box<dyn std::error::Error>> {
    let emulated = GuestTarget {
        execution_mode: Some(GuestExecutionMode::Emulated),
        ..ARM64
    };
    for provider in CONTAINER_PROVIDERS {
        let registry = workers(provider, &[("arm64", Some(GuestArchitecture::Arm64))]).await?;
        let picked = picked_worker(&registry, provider, emulated).await;
        assert!(
            matches!(picked, Err(ProviderSelectionError::NoProviderAvailable)),
            "{provider:?} placed an emulated lease on {picked:?}"
        );
    }
    Ok(())
}
