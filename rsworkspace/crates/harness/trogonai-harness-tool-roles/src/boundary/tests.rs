use super::*;

#[test]
fn every_boundary_has_one_ownership_decision() {
    let expected = [
        Boundary::Acp,
        Boundary::LaunchConfiguration,
        Boundary::Persistence,
        Boundary::HostTools,
        Boundary::WorkspaceFileRead,
        Boundary::WorkspaceFileMutation,
        Boundary::WorkspaceSearch,
        Boundary::CapturedCommand,
        Boundary::ProcessSpawn,
        Boundary::PtySession,
        Boundary::DesktopOpen,
        Boundary::OutboundHttp,
        Boundary::Authentication,
        Boundary::McpClient,
        Boundary::McpInteraction,
        Boundary::RequestContext,
        Boundary::Instructions,
        Boundary::KnowledgeServices,
        Boundary::SkillService,
        Boundary::MemoryService,
        Boundary::WebSearch,
        Boundary::WebFetch,
        Boundary::ResultArtifacts,
        Boundary::MediaArtifacts,
        Boundary::Interaction,
        Boundary::NotificationCue,
        Boundary::TraceDiagnostics,
        Boundary::HostNotificationSink,
        Boundary::SupervisedTasks,
        Boundary::ToolRole,
        Boundary::ProviderRole,
        Boundary::HookRole,
        Boundary::McpServerRole,
    ];
    let actual = BOUNDARY_INVENTORY
        .iter()
        .map(|entry| entry.boundary)
        .collect::<BTreeSet<_>>();

    assert_eq!(actual, expected.into_iter().collect());
    assert_eq!(actual.len(), BOUNDARY_INVENTORY.len());
}

#[test]
fn optional_roles_have_active_production_adapters() {
    let tool = BOUNDARY_INVENTORY
        .iter()
        .find(|owner| owner.boundary == Boundary::ToolRole)
        .expect("tool role ownership");
    assert_eq!(tool.caller, Location::NativeHost);
    assert_eq!(tool.service, Location::RoleComponent);
    assert_eq!(tool.support, BoundarySupport::Active);

    for boundary in [Boundary::ProviderRole, Boundary::HookRole, Boundary::McpServerRole] {
        let owner = BOUNDARY_INVENTORY
            .iter()
            .find(|owner| owner.boundary == boundary)
            .expect("role ownership");
        assert_eq!(owner.caller, Location::NativeHost);
        assert_eq!(owner.service, Location::RoleComponent);
        assert_eq!(owner.support, BoundarySupport::Active);
    }
}

#[test]
fn combined_inventory_rows_do_not_overstate_active_operations() {
    let support = |boundary| {
        BOUNDARY_INVENTORY
            .iter()
            .find(|owner| owner.boundary == boundary)
            .expect("boundary ownership")
            .support
    };

    assert_eq!(support(Boundary::WorkspaceFileRead), BoundarySupport::Active);
    assert_eq!(support(Boundary::WorkspaceSearch), BoundarySupport::Active);
    assert_eq!(support(Boundary::WorkspaceFileMutation), BoundarySupport::Active);
    assert_eq!(support(Boundary::CapturedCommand), BoundarySupport::Active);
    assert_eq!(support(Boundary::McpClient), BoundarySupport::Active);
    assert_eq!(support(Boundary::McpInteraction), BoundarySupport::Unsupported);
    assert_eq!(support(Boundary::ProcessSpawn), BoundarySupport::Active);
    assert_eq!(support(Boundary::PtySession), BoundarySupport::Active);
    assert_eq!(support(Boundary::DesktopOpen), BoundarySupport::Active);
    assert_eq!(support(Boundary::ResultArtifacts), BoundarySupport::Active);
    assert_eq!(support(Boundary::MediaArtifacts), BoundarySupport::Active);
    assert_eq!(support(Boundary::NotificationCue), BoundarySupport::Active);
    assert_eq!(support(Boundary::TraceDiagnostics), BoundarySupport::Active);
    assert_eq!(support(Boundary::HostNotificationSink), BoundarySupport::Unsupported);
    assert_eq!(support(Boundary::RequestContext), BoundarySupport::Active);
    assert_eq!(support(Boundary::Instructions), BoundarySupport::Active);
    assert_eq!(support(Boundary::SkillService), BoundarySupport::Active);
    for boundary in [Boundary::MemoryService, Boundary::WebSearch, Boundary::WebFetch] {
        assert_eq!(support(boundary), BoundarySupport::Unsupported);
    }
}

#[test]
fn exact_versions_are_checked_before_role_activation() {
    assert_eq!(
        validate_registration(ContractPackage::Embed, ContractVersion::V0_1_0),
        Ok(())
    );
    assert_eq!(
        validate_registration(ContractPackage::Context, ContractVersion::V0_1_0),
        Ok(())
    );
    assert_eq!(
        validate_registration(ContractPackage::Invocation, ContractVersion::V0_1_0),
        Ok(())
    );
    assert_eq!(
        validate_registration(
            ContractPackage::Tool,
            ContractVersion {
                major: 0,
                minor: 2,
                patch: 0,
            }
        ),
        Err(RegistrationError::IncompatibleVersion)
    );
    assert_eq!(
        validate_role_registration(ComponentRole::Tool, ContractPackage::Provider, ContractVersion::V0_1_0,),
        Err(RegistrationError::WrongPackage)
    );
    assert_eq!(
        validate_role_registration(ComponentRole::Tool, ContractPackage::Tool, ContractVersion::V0_1_0,),
        Ok(())
    );
    assert_eq!(
        validate_role_registration(
            ComponentRole::Provider,
            ContractPackage::Provider,
            ContractVersion::V0_1_0,
        ),
        Ok(())
    );
}

#[test]
fn workspace_observation_does_not_grant_execution() {
    let authority = CapabilityAuthority::new(ComponentProfile::Core);
    authority
        .grant(Capability::WorkspaceInfo)
        .expect("workspace info is declared");
    authority
        .set_available(Capability::WorkspaceInfo, true)
        .expect("workspace info is granted");
    let catalog = authority.snapshot();

    assert!(catalog.declared(Capability::WorkspaceExecute));
    assert!(catalog.available(Capability::WorkspaceInfo));
    assert!(!catalog.granted(Capability::WorkspaceExecute));
    assert!(!catalog.available(Capability::WorkspaceExecute));
    assert_eq!(catalog.advertised().collect::<Vec<_>>(), [Capability::WorkspaceInfo]);
}

#[test]
fn disabled_services_do_not_advertise_their_operations() {
    let authority = CapabilityAuthority::new(ComponentProfile::Terminal);
    authority.grant(Capability::Terminal).expect("terminal is declared");
    let disabled = authority.snapshot();
    assert!(disabled.granted(Capability::Terminal));
    assert!(!disabled.available(Capability::Terminal));
    assert!(disabled.advertised().next().is_none());

    authority
        .set_available(Capability::Terminal, true)
        .expect("terminal is granted");
    assert_eq!(
        authority.snapshot().advertised().collect::<Vec<_>>(),
        [Capability::Terminal]
    );
}

#[test]
fn unsupported_product_services_are_known_but_never_declared() {
    let catalog = CapabilityAuthority::new(ComponentProfile::Terminal).snapshot();
    for operation in [
        Capability::SkillService,
        Capability::MemoryService,
        Capability::WebSearch,
        Capability::WebFetch,
    ] {
        let state = catalog
            .states()
            .find(|state| state.operation == operation)
            .expect("known capability");
        assert!(!state.declared);
        assert!(!state.granted);
        assert!(!state.available);
    }
}

#[test]
fn active_profiles_declare_context_without_declaring_host_interaction() {
    let interaction = BOUNDARY_INVENTORY
        .iter()
        .find(|ownership| ownership.boundary == Boundary::Interaction)
        .expect("interaction ownership");
    assert_eq!(interaction.caller, Location::EmbedGuest);
    assert_eq!(interaction.service, Location::EmbedGuest);
    assert_eq!(interaction.support, BoundarySupport::Active);

    for profile in [
        ComponentProfile::Core,
        ComponentProfile::Terminal,
        ComponentProfile::Embed,
    ] {
        let catalog = CapabilityAuthority::new(profile).snapshot();
        assert!(catalog.declared(Capability::WorkspaceContext));
        assert!(catalog.declared(Capability::Instructions));
        assert!(!catalog.declared(Capability::Interaction));
    }
}

#[test]
fn revocation_invalidates_catalogs_and_removes_advertisements() {
    let authority = CapabilityAuthority::new(ComponentProfile::Core);
    authority.grant(Capability::ToolCatalog).expect("catalog is declared");
    authority
        .set_available(Capability::ToolCatalog, true)
        .expect("catalog is granted");
    let before = authority.snapshot();
    assert!(before.is_current(&authority));

    authority.revoke(Capability::ToolCatalog).expect("catalog is declared");
    let after = authority.snapshot();
    assert!(!before.is_current(&authority));
    assert!(after.is_current(&authority));
    assert!(!after.granted(Capability::ToolCatalog));
    assert!(!after.available(Capability::ToolCatalog));
}

#[test]
fn availability_requires_a_declared_grant() {
    let authority = CapabilityAuthority::new(ComponentProfile::Core);
    assert_eq!(
        authority.set_available(Capability::WorkspaceExecute, true),
        Err(CapabilityError::NotGranted)
    );
    assert_eq!(authority.grant(Capability::Terminal), Err(CapabilityError::Undeclared));
}

#[test]
fn skills_embed_profile_exclusively_declares_skill_service_with_epoch_invalidation() {
    for profile in [
        ComponentProfile::Core,
        ComponentProfile::Embed,
        ComponentProfile::Terminal,
        ComponentProfile::Tool,
        ComponentProfile::Provider,
    ] {
        let authority = CapabilityAuthority::new(profile);
        let snapshot = authority.snapshot();
        assert!(!snapshot.declared(Capability::SkillService));
        assert!(!snapshot.granted(Capability::SkillService));
        assert!(!snapshot.available(Capability::SkillService));
        assert_eq!(
            authority.grant(Capability::SkillService),
            Err(CapabilityError::Undeclared)
        );
    }

    let authority = CapabilityAuthority::new(ComponentProfile::SkillsEmbed);
    let initial = authority.snapshot();
    assert!(initial.declared(Capability::SkillService));
    assert!(!initial.granted(Capability::SkillService));
    assert!(!initial.available(Capability::SkillService));
    assert!(!initial.declared(Capability::Terminal));
    assert!(!initial.declared(Capability::OauthStore));

    let granted_epoch = authority
        .grant(Capability::SkillService)
        .expect("SkillService is declared on SkillsEmbed");
    assert!(granted_epoch > initial.epoch());
    assert!(!initial.is_current(&authority));

    let available_epoch = authority
        .set_available(Capability::SkillService, true)
        .expect("SkillService was granted");
    assert!(available_epoch > granted_epoch);
    let active = authority.snapshot();
    assert!(active.granted(Capability::SkillService));
    assert!(active.available(Capability::SkillService));

    let unavailable_epoch = authority
        .set_available(Capability::SkillService, false)
        .expect("toggle availability");
    assert!(unavailable_epoch > available_epoch);
    assert!(!active.is_current(&authority));
    let paused = authority.snapshot();
    assert!(paused.granted(Capability::SkillService));
    assert!(!paused.available(Capability::SkillService));

    let revoked_epoch = authority.revoke(Capability::SkillService).expect("revoke SkillService");
    assert!(revoked_epoch > unavailable_epoch);
    assert!(!paused.is_current(&authority));
    let revoked = authority.snapshot();
    assert!(revoked.declared(Capability::SkillService));
    assert!(!revoked.granted(Capability::SkillService));
    assert!(!revoked.available(Capability::SkillService));
}
