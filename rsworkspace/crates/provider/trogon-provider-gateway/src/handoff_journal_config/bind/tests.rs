use nkeys::{KeyPair, XKey};
use trogon_identity_types::SubjectPrincipal;
use trogon_model_access::provider_connection::validation::session::SupervisedSessionScope;
use trogon_nats::NatsToken;
use trogon_secrets_client::{ServiceXkey, TenantAccount};
use trogon_session_store::SessionKey;

use super::{JournalIssuers, WorkerIdentity, pins_from_workers};
use crate::handoff_journal_config::HandoffJournalConfigError;

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn scope(account: &TenantAccount, id: &str) -> SupervisedSessionScope {
    SupervisedSessionScope {
        tenant: account.clone(),
        key: SessionKey::new(NatsToken::new("workspace").unwrap(), id).unwrap(),
        caller: SubjectPrincipal::from_tokens("service", "executor").unwrap(),
    }
}

fn service(id: &str) -> SubjectPrincipal {
    SubjectPrincipal::from_tokens("service", id).unwrap()
}

fn xkey() -> ServiceXkey {
    ServiceXkey::from_public_key(&XKey::new().public_key()).unwrap()
}

#[test]
fn pins_bind_two_sessions_to_their_own_outcome_writers() {
    let account = tenant();
    let other = tenant();
    let sender = WorkerIdentity {
        scope: &scope(&account, "lead"),
        tenant: &account,
        writer: &service("sender-executor"),
    };
    let recipient = WorkerIdentity {
        scope: &scope(&account, "review"),
        tenant: &account,
        writer: &service("recipient-executor"),
    };
    let primary = xkey();
    let recovery = xkey();
    let issuers = || JournalIssuers {
        primary: primary.clone(),
        recovery: recovery.clone(),
    };
    let pins = pins_from_workers(sender, recipient, issuers()).expect("compatible workers");
    assert_eq!(pins.tenant, account);
    assert_eq!(pins.sender.principal(), sender.writer);
    assert_eq!(pins.recipient.principal(), recipient.writer);
    assert!(pins.primary_xkey.public_key() == primary.public_key());
    assert!(pins.recovery_xkey.public_key() == recovery.public_key());

    let person = SubjectPrincipal::from_tokens("person", "writer").unwrap();
    let other_scope = scope(&other, "review");
    for (left, right) in [
        (
            sender,
            WorkerIdentity {
                scope: sender.scope,
                ..recipient
            },
        ),
        (
            sender,
            WorkerIdentity {
                scope: &other_scope,
                tenant: &other,
                ..recipient
            },
        ),
        (
            WorkerIdentity {
                tenant: &other,
                ..sender
            },
            recipient,
        ),
        (
            sender,
            WorkerIdentity {
                tenant: &other,
                ..recipient
            },
        ),
        (
            WorkerIdentity {
                writer: &person,
                ..sender
            },
            recipient,
        ),
        (
            sender,
            WorkerIdentity {
                writer: sender.writer,
                ..recipient
            },
        ),
    ] {
        assert!(matches!(
            pins_from_workers(left, right, issuers()),
            Err(HandoffJournalConfigError::Pins)
        ));
    }
    let shared = JournalIssuers {
        primary: primary.clone(),
        recovery: primary,
    };
    assert!(matches!(
        pins_from_workers(sender, recipient, shared),
        Err(HandoffJournalConfigError::Pins)
    ));
}
