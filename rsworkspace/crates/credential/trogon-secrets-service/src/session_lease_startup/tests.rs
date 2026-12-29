use nkeys::KeyPair;
use trogon_std::env::InMemoryEnv;

use super::*;
use crate::session_lease_access::SessionLeaseOperation;
use crate::session_lease_section_wire::{SessionLeaseGrantWire, SessionLeaseSectionWire};
use crate::{ConfigSetting, ServiceConfigError};

fn tenant() -> String {
    KeyPair::new_account().public_key()
}

fn env() -> InMemoryEnv {
    InMemoryEnv::new()
}

fn grant(service: &str, operation: &str) -> SessionLeaseGrantWire {
    SessionLeaseGrantWire {
        service: service.to_owned(),
        operation: operation.to_owned(),
    }
}

fn enabled_wire(tenant: &str, capacity: usize, grants: Vec<SessionLeaseGrantWire>) -> SessionLeaseSectionWire {
    SessionLeaseSectionWire {
        enabled: Some(true),
        tenant: Some(tenant.to_owned()),
        capacity: Some(capacity),
        boot_file: None,
        grants,
    }
}

#[test]
fn absent_config_leaves_the_issuer_disabled_with_no_default_grants() {
    let startup = SessionLeaseStartup::from_wire(SessionLeaseSectionWire::default(), &env()).unwrap();
    assert_eq!(startup, SessionLeaseStartup::Disabled);
    assert!(!startup.is_enabled());
    assert!(startup.policy().is_none());
}

#[test]
fn explicit_disabled_config_serves_nothing() {
    let wire = SessionLeaseSectionWire {
        enabled: Some(false),
        tenant: Some(tenant()),
        capacity: Some(2),
        boot_file: Some("/run/secrets/session-lease-boot".to_owned()),
        grants: vec![grant("writer", "seal")],
    };
    assert_eq!(
        SessionLeaseStartup::from_wire(wire, &env()).unwrap(),
        SessionLeaseStartup::Disabled
    );
}

#[test]
fn enabled_policy_exposes_a_validated_iterable_of_exact_scopes() {
    let account = tenant();
    let wire = enabled_wire(
        &account,
        4,
        vec![
            grant("session-writer", "seal"),
            grant("session-writer", "open"),
            grant("session-reader", "open"),
        ],
    );
    let SessionLeaseStartup::Enabled(policy) = SessionLeaseStartup::from_wire(wire, &env()).unwrap() else {
        panic!("expected enabled policy");
    };
    assert_eq!(policy.tenant().as_str(), account);
    assert_eq!(policy.capacity().get(), 4);
    let scopes: Vec<_> = policy.scopes().cloned().collect();
    assert_eq!(scopes.len(), 3);
    assert_eq!(scopes[0].operation(), SessionLeaseOperation::Seal);
    assert_eq!(scopes[1].operation(), SessionLeaseOperation::Open);
    assert_eq!(scopes[2].principal().id().as_str(), "session-reader");
    assert!(scopes.iter().all(|scope| scope.tenant().as_str() == account));
}

#[test]
fn enabled_without_grants_fails_closed_as_unserved() {
    let wire = enabled_wire(&tenant(), 1, Vec::new());
    assert!(matches!(
        SessionLeaseStartup::from_wire(wire, &env()),
        Err(ServiceConfigError::SessionLease(
            SessionLeaseStartupError::EnabledWithoutGrants
        ))
    ));
}

#[test]
fn enabled_requires_tenant_and_capacity() {
    let account = tenant();
    let missing_tenant = SessionLeaseSectionWire {
        enabled: Some(true),
        tenant: None,
        capacity: Some(1),
        boot_file: None,
        grants: vec![grant("writer", "seal")],
    };
    assert!(matches!(
        SessionLeaseStartup::from_wire(missing_tenant, &env()),
        Err(ServiceConfigError::Missing {
            setting: ConfigSetting::SessionLeaseTenant
        })
    ));

    let missing_capacity = SessionLeaseSectionWire {
        enabled: Some(true),
        tenant: Some(account),
        capacity: None,
        boot_file: None,
        grants: vec![grant("writer", "seal")],
    };
    assert!(matches!(
        SessionLeaseStartup::from_wire(missing_capacity, &env()),
        Err(ServiceConfigError::Missing {
            setting: ConfigSetting::SessionLeaseCapacity
        })
    ));
}

#[test]
fn zero_capacity_and_overflow_are_refused() {
    let account = tenant();
    assert!(matches!(
        SessionLeaseStartup::from_wire(enabled_wire(&account, 0, vec![grant("writer", "seal")]), &env()),
        Err(ServiceConfigError::Zero {
            setting: ConfigSetting::SessionLeaseCapacity
        })
    ));
    assert!(matches!(
        SessionLeaseStartup::from_wire(
            enabled_wire(&account, 1, vec![grant("writer", "seal"), grant("writer", "open")],),
            &env(),
        ),
        Err(ServiceConfigError::SessionLease(
            SessionLeaseStartupError::CapacityExceeded { capacity: 1, grants: 2 }
        ))
    ));
}

#[test]
fn duplicates_wildcards_and_unknown_operations_are_refused() {
    let account = tenant();
    let duplicate = SessionLeaseStartup::from_wire(
        enabled_wire(&account, 2, vec![grant("writer", "seal"), grant("writer", "seal")]),
        &env(),
    )
    .unwrap_err();
    let expected = SessionLeaseScope::parse(&format!(
        "{account}.sealing.v1.lease.service.writer.SESSION_EVENTS.seal"
    ))
    .unwrap();
    match duplicate {
        ServiceConfigError::SessionLease(SessionLeaseStartupError::DuplicateGrant { scope }) => {
            assert_eq!(scope, expected);
        }
        other => panic!("expected duplicate grant, got {other:?}"),
    }
    assert!(matches!(
        SessionLeaseStartup::from_wire(enabled_wire(&account, 1, vec![grant("*", "seal")]), &env()),
        Err(ServiceConfigError::SessionLease(SessionLeaseStartupError::Wildcard))
    ));
    assert!(matches!(
        SessionLeaseStartup::from_wire(enabled_wire(&account, 1, vec![grant("writer", "close")]), &env()),
        Err(ServiceConfigError::SessionLease(SessionLeaseStartupError::Operation(_)))
    ));
    assert!(matches!(
        SessionLeaseStartup::from_wire(enabled_wire("not-an-account", 1, vec![grant("writer", "seal")]), &env()),
        Err(ServiceConfigError::SessionLease(SessionLeaseStartupError::Tenant(_)))
    ));
}

#[test]
fn environment_can_opt_in_and_bind_the_tenant_without_a_coordination_file() {
    let account = tenant();
    let env = env();
    env.set(ConfigSetting::SessionLeaseEnabled.env(), "true");
    env.set(ConfigSetting::SessionLeaseTenant.env(), &account);
    env.set(ConfigSetting::SessionLeaseCapacity.env(), "2");
    let wire = SessionLeaseSectionWire {
        enabled: Some(false),
        tenant: Some("ignored".to_owned()),
        capacity: Some(1),
        boot_file: Some("/run/secrets/ignored-boot".to_owned()),
        grants: vec![grant("writer", "seal"), grant("reader", "open")],
    };
    let SessionLeaseStartup::Enabled(policy) = SessionLeaseStartup::from_wire(wire, &env).unwrap() else {
        panic!("environment must enable the policy");
    };
    assert_eq!(policy.tenant().as_str(), account);
    assert_eq!(policy.capacity().get(), 2);
    assert_eq!(policy.scopes().len(), 2);
}

#[test]
fn an_invalid_enabled_boolean_is_refused() {
    let env = env();
    env.set(ConfigSetting::SessionLeaseEnabled.env(), "maybe");
    assert!(matches!(
        SessionLeaseStartup::from_wire(SessionLeaseSectionWire::default(), &env),
        Err(ServiceConfigError::NotABoolean {
            setting: ConfigSetting::SessionLeaseEnabled,
            ..
        })
    ));
}
