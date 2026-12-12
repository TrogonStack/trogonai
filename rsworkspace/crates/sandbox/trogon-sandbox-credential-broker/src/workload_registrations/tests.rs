use std::error::Error;
use std::num::NonZeroU64;
use std::time::{Duration, SystemTime};

use spiffe::SpiffeId;
use trogon_workload_identity::{RegistrationBinding, RegistrationSet, WorkloadRole};

use super::{AgentRegistration, WorkloadRegistrations};

const TRIAGE_ID: &str = "spiffe://trogon.test/acme/agents/triage-7";

fn set(registration: u64, trust: u64, agent: &str, expires_at: SystemTime) -> Result<RegistrationSet, Box<dyn Error>> {
    let revision = |value| NonZeroU64::new(value).ok_or("zero revision");
    Ok(RegistrationSet::new(
        NonZeroU64::MIN,
        revision(registration)?,
        revision(trust)?,
        expires_at,
        vec![RegistrationBinding::new(
            TRIAGE_ID,
            "acme",
            "tickets",
            WorkloadRole::Agent,
            Some(agent),
        )?],
        Vec::new(),
    )?)
}

#[test]
fn a_current_set_registers_its_agents_and_an_expired_one_does_not() -> Result<(), Box<dyn Error>> {
    let now = SystemTime::now();
    let id = SpiffeId::new(TRIAGE_ID)?;
    let registrations = WorkloadRegistrations::new();
    assert_eq!(
        registrations.agent(&id, "acme", "triage-7", now),
        AgentRegistration::Unregistered
    );
    assert!(registrations.replace("acme/tickets", set(1, 1, "triage-7", now + Duration::from_secs(60))?));
    assert_eq!(
        registrations.agent(&id, "acme", "triage-7", now),
        AgentRegistration::Registered
    );
    assert_eq!(
        registrations.agent(&id, "acme", "billing-2", now),
        AgentRegistration::Unregistered
    );
    assert_eq!(
        registrations.agent(&id, "globex", "triage-7", now),
        AgentRegistration::Unregistered
    );
    assert_eq!(
        registrations.agent(&id, "acme", "triage-7", now + Duration::from_secs(60)),
        AgentRegistration::Expired
    );
    Ok(())
}

#[test]
fn a_withdrawn_scope_registers_nobody_until_replaced() -> Result<(), Box<dyn Error>> {
    let now = SystemTime::now();
    let id = SpiffeId::new(TRIAGE_ID)?;
    let registrations = WorkloadRegistrations::new();
    let current = set(1, 1, "triage-7", now + Duration::from_secs(60))?;
    assert!(registrations.replace("acme/tickets", current.clone()));
    registrations.withdraw("acme/tickets");
    assert!(!registrations.holds("acme/tickets"));
    assert_eq!(
        registrations.agent(&id, "acme", "triage-7", now),
        AgentRegistration::Unregistered
    );
    assert!(registrations.replace("acme/tickets", current));
    assert!(registrations.holds("acme/tickets"));
    Ok(())
}

#[test]
fn an_older_or_equivocating_set_withdraws_the_scope() -> Result<(), Box<dyn Error>> {
    let expires_at = SystemTime::now() + Duration::from_secs(60);
    let registrations = WorkloadRegistrations::new();
    assert!(registrations.replace("acme/tickets", set(2, 2, "triage-7", expires_at)?));
    assert!(!registrations.replace("acme/tickets", set(1, 2, "triage-7", expires_at)?));
    assert!(!registrations.holds("acme/tickets"));
    assert!(!registrations.replace("acme/tickets", set(2, 1, "triage-7", expires_at)?));
    assert!(!registrations.replace("acme/tickets", set(2, 2, "billing-2", expires_at)?));
    assert!(registrations.replace("acme/tickets", set(3, 2, "billing-2", expires_at)?));
    assert!(registrations.replace("other/tickets", set(1, 1, "triage-7", expires_at)?));
    Ok(())
}

#[test]
fn new_approved_roots_need_a_newer_trust_revision() -> Result<(), Box<dyn Error>> {
    let expires_at = SystemTime::now() + Duration::from_secs(60);
    let with_root = |registration, trust| -> Result<RegistrationSet, Box<dyn Error>> {
        let base = set(registration, trust, "triage-7", expires_at)?;
        Ok(RegistrationSet::new(
            base.recovery_fence(),
            base.registration_revision(),
            base.trust_revision(),
            expires_at,
            base.bindings().to_vec(),
            vec![[7; 32]],
        )?)
    };
    let registrations = WorkloadRegistrations::new();
    assert!(registrations.replace("acme/tickets", set(1, 1, "triage-7", expires_at)?));
    assert!(!registrations.replace("acme/tickets", with_root(2, 1)?));
    assert!(!registrations.holds("acme/tickets"));
    assert!(registrations.replace("acme/tickets", with_root(2, 2)?));
    assert!(registrations.holds("acme/tickets"));
    Ok(())
}
