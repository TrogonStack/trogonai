use nkeys::KeyPair;
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_session_store::SessionKey;

use super::{RegistryHandoffError, SupervisedSessionScope, TenantAccount, require_handoff_scope};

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

#[test]
fn handoff_pins_require_one_tenant_and_distinct_sessions() {
    let account = tenant();
    let other = tenant();
    let sender = scope(&account, "lead");
    let recipient = scope(&account, "review");

    assert!(require_handoff_scope(&sender, &account, &recipient, &account).is_ok());
    assert!(matches!(
        require_handoff_scope(&sender, &account, &sender, &account),
        Err(RegistryHandoffError::Pins)
    ));
    assert!(matches!(
        require_handoff_scope(&sender, &account, &scope(&other, "review"), &other),
        Err(RegistryHandoffError::Pins)
    ));
    assert!(matches!(
        require_handoff_scope(&sender, &other, &recipient, &account),
        Err(RegistryHandoffError::Pins)
    ));

    assert!(matches!(
        require_handoff_scope(&sender, &account, &recipient, &other),
        Err(RegistryHandoffError::Pins)
    ));
}
