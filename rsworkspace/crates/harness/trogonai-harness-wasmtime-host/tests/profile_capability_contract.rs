//! Cross-profile capability matrix contract tests.
//!
//! Verifies declared capabilities, default-deny authority, profile exclusivity,
//! and `HostState` skill-profile isolation without requiring built guest binaries.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::BTreeSet;

use trogonai_harness_skills::{HostSkill, SkillCatalog};
use trogonai_harness_wasmtime_host::skills_embed::trogonstack::trogonai::host_skills::SkillError;
use trogonai_harness_wasmtime_host::{
    Capability, CapabilityAuthority, CapabilityError, ComponentProfile, ComponentRole, ContractPackage,
    ContractVersion, HostState, RegistrationError, declared_capabilities, supported_version,
    validate_role_registration,
};

const ALL_PROFILES: [ComponentProfile; 6] = [
    ComponentProfile::Core,
    ComponentProfile::Embed,
    ComponentProfile::SkillsEmbed,
    ComponentProfile::Terminal,
    ComponentProfile::Tool,
    ComponentProfile::Provider,
];

const NEVER_DECLARED: [Capability; 5] = [
    Capability::OauthStore,
    Capability::Interaction,
    Capability::MemoryService,
    Capability::WebSearch,
    Capability::WebFetch,
];

fn set(capabilities: &[Capability]) -> BTreeSet<Capability> {
    capabilities.iter().copied().collect()
}

fn sample_catalog() -> SkillCatalog {
    let skill = HostSkill::new("contract-check", "Verify profile bounds", "Check invariants.").expect("valid skill");
    SkillCatalog::new([skill]).expect("valid catalog")
}

#[test]
fn profile_capability_sets_match_documented_inheritance_and_exclusivity() {
    let core = set(declared_capabilities(ComponentProfile::Core));
    let embed = set(declared_capabilities(ComponentProfile::Embed));
    let skills_embed = set(declared_capabilities(ComponentProfile::SkillsEmbed));
    let terminal = set(declared_capabilities(ComponentProfile::Terminal));
    let tool = set(declared_capabilities(ComponentProfile::Tool));
    let provider = set(declared_capabilities(ComponentProfile::Provider));

    assert_eq!(core, embed, "Core and Embed must declare identical capabilities");

    let mut expected_skills_embed = embed.clone();
    assert!(expected_skills_embed.insert(Capability::SkillService));
    assert_eq!(
        skills_embed, expected_skills_embed,
        "SkillsEmbed must add only SkillService to Embed"
    );

    let mut expected_terminal = core.clone();
    assert!(expected_terminal.insert(Capability::Terminal));
    assert_eq!(terminal, expected_terminal, "Terminal must add only Terminal to Core");

    assert_eq!(tool, set(&[Capability::ToolCall]));
    assert_eq!(provider, set(&[Capability::ProviderTurn]));

    for profile in ALL_PROFILES {
        let declared = set(declared_capabilities(profile));
        for forbidden in NEVER_DECLARED {
            assert!(
                !declared.contains(&forbidden),
                "{profile:?} must not declare {forbidden:?}"
            );
        }
        assert_eq!(
            declared.contains(&Capability::SkillService),
            profile == ComponentProfile::SkillsEmbed,
            "SkillService must be exclusive to SkillsEmbed"
        );
        assert_eq!(
            declared.contains(&Capability::Terminal),
            profile == ComponentProfile::Terminal,
            "Terminal must be exclusive to Terminal"
        );
        assert_eq!(
            declared.contains(&Capability::ProviderTurn),
            profile == ComponentProfile::Provider,
            "ProviderTurn must be exclusive to Provider"
        );
    }
}

#[test]
fn every_profile_starts_default_denied_and_refuses_undeclared_or_ungranted_transitions() {
    for profile in ALL_PROFILES {
        let authority = CapabilityAuthority::new(profile);
        let declared = set(declared_capabilities(profile));
        let initial = authority.snapshot();

        assert_eq!(initial.profile(), profile);
        assert_eq!(initial.epoch().get(), 0);
        assert!(initial.advertised().next().is_none());

        for capability in Capability::ALL {
            if declared.contains(&capability) {
                assert!(initial.declared(capability));
                assert!(!initial.granted(capability));
                assert!(!initial.available(capability));
                assert_eq!(
                    authority.set_available(capability, true),
                    Err(CapabilityError::NotGranted),
                    "{profile:?} must refuse availability before grant for {capability:?}"
                );
            } else {
                assert!(!initial.declared(capability));
                assert_eq!(
                    authority.grant(capability),
                    Err(CapabilityError::Undeclared),
                    "{profile:?} must refuse granting undeclared {capability:?}"
                );
                assert_eq!(
                    authority.set_available(capability, true),
                    Err(CapabilityError::Undeclared),
                    "{profile:?} must refuse availability for undeclared {capability:?}"
                );
                assert_eq!(
                    authority.revoke(capability),
                    Err(CapabilityError::Undeclared),
                    "{profile:?} must refuse revoking undeclared {capability:?}"
                );
            }
        }
    }
}

#[test]
fn host_state_keeps_optional_capabilities_denied_until_explicit_profile_and_grant() {
    let denied = HostState::denied();
    let denied_catalog = denied.capability_catalog();
    assert_eq!(denied_catalog.profile(), ComponentProfile::Core);
    assert!(denied_catalog.advertised().next().is_none());
    assert!(matches!(denied.host_skills_catalog(), Err(SkillError::Denied)));

    let mut with_skills_on_core = HostState::in_memory().with_skills(sample_catalog());
    let core_catalog = with_skills_on_core.capability_catalog();
    assert_eq!(core_catalog.profile(), ComponentProfile::Core);
    assert!(!core_catalog.declared(Capability::SkillService));
    assert!(!core_catalog.granted(Capability::SkillService));
    assert!(matches!(
        with_skills_on_core.host_skills_catalog(),
        Err(SkillError::Denied)
    ));

    for optional in [
        Capability::OauthStore,
        Capability::WorkspaceExecute,
        Capability::ToolCatalog,
        Capability::ToolCall,
        Capability::UrlOpen,
        Capability::OutboundHttp,
        Capability::McpClient,
        Capability::Terminal,
        Capability::SkillService,
    ] {
        assert!(
            !core_catalog.granted(optional) && !core_catalog.available(optional),
            "in_memory default host must not grant optional or undeclared capability {optional:?}"
        );
    }

    with_skills_on_core.activate_skills_embed();
    let skills_catalog = with_skills_on_core.capability_catalog();
    assert_eq!(skills_catalog.profile(), ComponentProfile::SkillsEmbed);
    assert!(skills_catalog.declared(Capability::SkillService));
    assert!(skills_catalog.granted(Capability::SkillService));
    assert!(skills_catalog.available(Capability::SkillService));
    assert!(with_skills_on_core.host_skills_catalog().is_ok());

    let mut skills_without_catalog = HostState::in_memory();
    skills_without_catalog.activate_skills_embed();
    let ungranted_skills = skills_without_catalog.capability_catalog();
    assert!(ungranted_skills.declared(Capability::SkillService));
    assert!(!ungranted_skills.granted(Capability::SkillService));
    assert!(matches!(
        skills_without_catalog.host_skills_catalog(),
        Err(SkillError::Denied)
    ));
}

#[test]
fn role_registration_matches_active_and_contract_only_role_boundary() {
    for (role, package) in [
        (ComponentRole::Tool, ContractPackage::Tool),
        (ComponentRole::Provider, ContractPackage::Provider),
        (ComponentRole::Hook, ContractPackage::Hook),
        (ComponentRole::McpServer, ContractPackage::Mcp),
    ] {
        let version = supported_version(package).expect("active role has supported version");
        assert_eq!(validate_role_registration(role, package, version), Ok(()));
    }

    assert_eq!(
        validate_role_registration(
            ComponentRole::LanguageServer,
            ContractPackage::Lsp,
            ContractVersion::V0_1_0,
        ),
        Err(RegistrationError::ContractOnly)
    );
}
