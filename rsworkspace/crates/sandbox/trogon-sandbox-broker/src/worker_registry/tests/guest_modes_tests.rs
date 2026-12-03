use super::*;

#[tokio::test]
async fn guest_selection_requires_a_matching_targeted_worker() -> Result<(), Box<dyn std::error::Error>> {
    use trogon_sandbox_contract::{
        GuestAccelerator, GuestArchitecture, GuestExecutionMode, GuestOs, GuestRuntime, GuestTarget,
    };

    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    let provider = ProviderKind::DarwinVm;
    for (name, mode, tier, protocol) in [
        (
            "native",
            GuestExecutionMode::Native,
            IsolationTier::MicroVm,
            WorkerDispatchProtocol::TargetedV1,
        ),
        (
            "wasm",
            GuestExecutionMode::Wasm,
            IsolationTier::WasmMicroVm,
            WorkerDispatchProtocol::TargetedV1,
        ),
        (
            "emulated",
            GuestExecutionMode::Emulated,
            IsolationTier::EmulatedVm,
            WorkerDispatchProtocol::TargetedV1,
        ),
        (
            "legacy",
            GuestExecutionMode::Wasm,
            IsolationTier::MicroVm,
            WorkerDispatchProtocol::Legacy,
        ),
    ] {
        let mut beat = hb(name, provider, 0, 4, Duration::ZERO)?;
        beat.dispatch_protocol = protocol;
        beat.profile.provider = provider;
        beat.profile.placement.guest = Some(GuestRuntime {
            os: GuestOs::Darwin,
            architecture: GuestArchitecture::Arm64,
            execution_mode: mode,
            accelerator: (name == "native").then_some(GuestAccelerator::Metal),
        });
        beat.profile.isolation.supported_tiers = vec![tier];
        beat.profile.resources.enforces_cpu_time_limit = (mode == GuestExecutionMode::Wasm).into();
        registry.inject(beat).await;
    }
    let target = GuestTarget {
        os: GuestOs::Darwin,
        architecture: GuestArchitecture::Arm64,
        execution_mode: None,
        accelerator: None,
    };
    let strict = CapabilityRequirements {
        needs_cpu_time_limit: true.into(),
        ..Default::default()
    };
    for (mode, expected) in [(None, Some("wasm")), (Some(GuestExecutionMode::Native), None)] {
        let result = select_provider_with_constraints(
            &*registry,
            &[provider],
            Some(&strict),
            None,
            WorkerSelectionConstraints {
                guest: Some(GuestTarget {
                    execution_mode: mode,
                    ..target
                }),
                ..Default::default()
            },
        )
        .await;
        match expected {
            Some(id) => assert_eq!(
                result.map_err(|e| format!("{e:?}"))?.worker_id,
                Some(WorkerId::new(id)?)
            ),
            None => assert!(matches!(
                result,
                Err(ProviderSelectionError::NoWorkerSatisfiesCapabilities(_))
            )),
        }
    }
    for (guest, isolation_tier, expected) in [
        (Some(target), Some(IsolationTier::MicroVm), Some("native")),
        (Some(target), Some(IsolationTier::EmulatedVm), None),
        (
            Some(GuestTarget {
                execution_mode: Some(GuestExecutionMode::Emulated),
                ..target
            }),
            Some(IsolationTier::EmulatedVm),
            Some("emulated"),
        ),
        (
            Some(GuestTarget {
                execution_mode: Some(GuestExecutionMode::Emulated),
                ..target
            }),
            Some(IsolationTier::MicroVm),
            None,
        ),
        (
            Some(GuestTarget {
                accelerator: Some(GuestAccelerator::Metal),
                ..target
            }),
            None,
            Some("native"),
        ),
        (
            Some(GuestTarget {
                accelerator: Some(GuestAccelerator::Metal),
                execution_mode: Some(GuestExecutionMode::Wasm),
                ..target
            }),
            None,
            None,
        ),
        (
            Some(GuestTarget {
                execution_mode: Some(GuestExecutionMode::Wasm),
                ..target
            }),
            None,
            Some("wasm"),
        ),
        (
            Some(GuestTarget {
                execution_mode: Some(GuestExecutionMode::Wasm),
                ..target
            }),
            Some(IsolationTier::MicroVm),
            None,
        ),
        (
            Some(GuestTarget {
                architecture: GuestArchitecture::Amd64,
                ..target
            }),
            None,
            None,
        ),
        (
            Some(GuestTarget {
                os: GuestOs::Linux,
                ..target
            }),
            None,
            None,
        ),
        (None, None, None),
    ] {
        let selection = select_provider_with_constraints(
            &*registry,
            &[provider],
            None,
            None,
            WorkerSelectionConstraints {
                guest,
                isolation_tier,
                ..Default::default()
            },
        )
        .await;
        match expected {
            Some(worker) => assert_eq!(
                selection.map_err(|err| format!("{err:?}"))?.worker_id,
                Some(WorkerId::new(worker)?)
            ),
            None => assert!(matches!(selection, Err(ProviderSelectionError::NoProviderAvailable))),
        }
    }
    Ok(())
}

#[tokio::test]
async fn software_emulation_cannot_satisfy_a_hardware_isolation_floor() -> Result<(), Box<dyn std::error::Error>> {
    use trogon_sandbox_contract::{GuestArchitecture, GuestExecutionMode, GuestOs, GuestTarget};
    let registry = InMemoryWorkerRegistry::new(Duration::from_secs(30));
    let provider = ProviderKind::DarwinVm;
    let target = GuestTarget {
        os: GuestOs::Darwin,
        architecture: GuestArchitecture::Arm64,
        execution_mode: Some(GuestExecutionMode::Emulated),
        accelerator: None,
    };
    let mut beat = hb("software", provider, 0, 4, Duration::ZERO)?;
    beat.dispatch_protocol = WorkerDispatchProtocol::TargetedV1;
    beat.profile.provider = provider;
    beat.profile.placement.guest = Some(GuestRuntime {
        os: target.os,
        architecture: target.architecture,
        execution_mode: GuestExecutionMode::Emulated,
        accelerator: None,
    });
    beat.profile.isolation.default_tier = IsolationTier::EmulatedVm;
    beat.profile.isolation.supported_tiers = vec![IsolationTier::EmulatedVm];
    registry.inject(beat).await;
    for floor in [
        IsolationTier::Container,
        IsolationTier::Bwrap,
        IsolationTier::UserSpaceKernel,
        IsolationTier::MicroVm,
        IsolationTier::FullVm,
        IsolationTier::WasmMicroVm,
    ] {
        let requirements = CapabilityRequirements {
            min_isolation_tier: Some(floor),
            ..Default::default()
        };
        assert!(matches!(
            select_provider_with_constraints(
                &*registry,
                &[provider],
                Some(&requirements),
                None,
                WorkerSelectionConstraints {
                    guest: Some(target),
                    ..Default::default()
                },
            )
            .await,
            Err(ProviderSelectionError::NoWorkerSatisfiesCapabilities(_))
        ));
    }
    Ok(())
}
