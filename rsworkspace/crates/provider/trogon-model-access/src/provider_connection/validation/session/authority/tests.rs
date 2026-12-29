use super::*;
use std::time::Duration;

use nkeys::KeyPair;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_secrets_client::TenantAccount;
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
