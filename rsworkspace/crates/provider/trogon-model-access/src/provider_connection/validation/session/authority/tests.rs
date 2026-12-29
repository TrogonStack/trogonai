use super::*;
use std::time::Duration;

use nkeys::KeyPair;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_secrets_client::TenantAccount;
use trogon_session_plan::{ManagedTurnPinParts, ManagedTurnPins};
use trogon_session_store::SessionKey;

use crate::provider_connection::validation::session::GrantError;

fn source_pins() -> SourceAccessPins {
    SourceAccessPins {
        tenant: TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap(),
        key: SessionKey::new(NatsToken::new("workspace").unwrap(), "session").unwrap(),
        grant_id: NatsToken::new("grant-1").unwrap(),
        caller: SubjectPrincipal::from_tokens("person", "source").unwrap(),
        plan_digest: [7; 32],
    }
}

fn turn_access() -> TurnAccessPins {
    let key = SessionKey::new(NatsToken::new("workspace").unwrap(), "session").unwrap();
    TurnAccessPins {
        tenant: TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap(),
        pins: ManagedTurnPins::new(ManagedTurnPinParts {
            caller: SubjectPrincipal::from_tokens("person", "reader").unwrap(),
            outcome_writer: SubjectPrincipal::from_tokens("service", "writer").unwrap(),
            key,
            plan_digest: [8; 32],
            execution_attempt_id: "attempt".into(),
            started_digest: [9; 32],
            turn_id: "turn-one".into(),
            user_message_id: "user-one".into(),
            assistant_message_id: "assistant-one".into(),
            prompt_text_digest: [10; 32],
        })
        .unwrap(),
    }
}

#[tokio::test]
async fn lost_or_replaced_approval_never_restores_an_old_grant() {
    let (owner, signal) = watch::channel(true);
    let acquire = || ApprovalLease::acquire(&signal, Instant::now() + Duration::from_secs(60));
    let first = acquire();
    first.require_live().unwrap();
    owner.send_replace(false);
    assert!(acquire().require_live().is_err());
    owner.send_replace(true);
    assert!(first.require_live().is_err());
    let second = acquire();
    second.require_live().unwrap();
    drop(owner);
    assert!(second.require_live().is_err());
    assert!(acquire().require_live().is_err());
    tokio::time::timeout(Duration::from_secs(1), second.withdrawn())
        .await
        .unwrap();
}

#[test]
fn approved_source_releases_caller_only_for_matching_live_pins() {
    let pins = source_pins();
    let (_owner, live) = watch::channel(true);
    let access = ApprovedSourceAccess::from_watch(pins.clone(), live, Instant::now() + Duration::from_secs(60));
    let (caller, lease) = access
        .into_authorized(&pins.tenant, &pins.key, &pins.plan_digest)
        .unwrap();
    assert_eq!(caller, pins.caller);
    lease.require_live().unwrap();

    let (_owner, live) = watch::channel(true);
    let access = ApprovedSourceAccess::from_watch(pins.clone(), live, Instant::now() + Duration::from_secs(60));
    let other_key = SessionKey::new(NatsToken::new("other").unwrap(), "session").unwrap();
    assert!(matches!(
        access.into_authorized(&pins.tenant, &other_key, &pins.plan_digest),
        Err(GrantError::Denied)
    ));

    let (owner, live) = watch::channel(true);
    let access = ApprovedSourceAccess::from_watch(pins.clone(), live, Instant::now() + Duration::from_secs(60));
    owner.send_replace(false);
    assert!(matches!(
        access.into_authorized(&pins.tenant, &pins.key, &pins.plan_digest),
        Err(GrantError::Revoked)
    ));
}

#[test]
fn approved_turn_releases_lease_only_for_matching_live_pins() {
    let access_pins = turn_access();
    let (_owner, live) = watch::channel(true);
    let access = ApprovedTurn::from_watch(access_pins.clone(), live, Instant::now() + Duration::from_secs(60));
    let lease = access.into_authorized(&access_pins.tenant, &access_pins.pins).unwrap();
    lease.require_live().unwrap();

    let (_owner, live) = watch::channel(true);
    let access = ApprovedTurn::from_watch(access_pins.clone(), live, Instant::now() + Duration::from_secs(60));
    let other_tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    assert!(matches!(
        access.into_authorized(&other_tenant, &access_pins.pins),
        Err(GrantError::Denied)
    ));

    let (_owner, live) = watch::channel(true);
    let access = ApprovedTurn::from_watch(access_pins.clone(), live, Instant::now() + Duration::from_secs(60));
    let mut changed = ManagedTurnPinParts {
        caller: access_pins.pins.caller().clone(),
        outcome_writer: access_pins.pins.outcome_writer().clone(),
        key: access_pins.pins.key().clone(),
        plan_digest: *access_pins.pins.plan_digest(),
        execution_attempt_id: access_pins.pins.execution_attempt_id().into(),
        started_digest: *access_pins.pins.started_digest(),
        turn_id: access_pins.pins.turn_id().into(),
        user_message_id: access_pins.pins.user_message_id().into(),
        assistant_message_id: access_pins.pins.assistant_message_id().into(),
        prompt_text_digest: *access_pins.pins.prompt_text_digest(),
    };
    changed.prompt_text_digest[0] ^= 1;
    let changed_pins = ManagedTurnPins::new(changed).unwrap();
    assert!(matches!(
        access.into_authorized(&access_pins.tenant, &changed_pins),
        Err(GrantError::Denied)
    ));

    let (owner, live) = watch::channel(true);
    let access = ApprovedTurn::from_watch(access_pins.clone(), live, Instant::now() + Duration::from_secs(60));
    owner.send_replace(false);
    assert!(matches!(
        access.into_authorized(&access_pins.tenant, &access_pins.pins),
        Err(GrantError::Revoked)
    ));
}
