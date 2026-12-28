//! The vault's sandbox binding adapter against the proxy's responder over a
//! real NATS server: the request is answered, the host becomes covered by
//! substitution (the substituted bytes are asserted in the crate's own tests), and a
//! repeat binds once.

use std::sync::Arc;
use std::time::Duration;

use trogon_agent_vault_domain::domain::{
    AttemptId, IdempotencyKey, ItemId, SecretVersion, SessionId, UseFailureReason, VariableName,
};
use trogon_agent_vault_service::adapters::sandbox_binding::NatsSandboxBinding;
use trogon_agent_vault_service::plaintext::Plaintext;
use trogon_agent_vault_service::ports::{SandboxBindingProcessor, VaultSecretStore};
use trogon_agent_vault_service::secret_store::CredentialSecretStore;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{DomainPattern, InjectHosts, LeaseId};
use trogon_sandbox_egress_proxy::vault_binding::{BindTarget, CredentialStoreSource, VaultBindingResponder};
use trogon_sandbox_egress_proxy::{RuntimeBindings, SecretSubstitution};
use trogon_sandbox_protocol::SentinelRegistry;
use trogon_secret_store::InMemorySecretStore;

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

const HOST: &str = "api.example.com";
const REAL: &str = "sk-live-0123456789abcdef";
const ITEM: &str = "itm_0194f1c2-7a3b-7c10-8d55-1f2a3b4c5d6e";
const ATTEMPT: &str = "att_0194f1c2-7a3b-7c10-8d55-1f2a3b4c5d6f";
const OTHER_ATTEMPT: &str = "att_0194f1c2-7a3b-7c10-8d55-1f2a3b4c5d70";

#[tokio::test]
async fn the_vault_binds_a_secret_into_a_running_lease_and_a_repeat_binds_once() -> TestResult<()> {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;

    // The vault writes the secret through its own store type, the proxy reads it back.
    let store = InMemorySecretStore::default();
    let vault_store = CredentialSecretStore::new(store.clone());
    let (secret_ref, version) = vault_store
        .write_new(&ItemId::parse(ITEM)?, &Plaintext::new(REAL.to_owned()))
        .await?;

    let substitution = SecretSubstitution::new(Arc::new(SentinelRegistry::new()));
    let hosts = InjectHosts::new(vec![DomainPattern::new(HOST)?])?;
    let bindings = Arc::new(RuntimeBindings::new(substitution.clone(), hosts));
    let responder = Arc::new(VaultBindingResponder::new(
        Arc::clone(&bindings),
        CredentialStoreSource::new(store),
        BindTarget::new("session-1", LeaseId::new("lease-1")),
    ));
    let task = responder
        .start(client.clone())
        .await
        .map_err(|error| error.to_string())?;

    let adapter = NatsSandboxBinding::new(client).with_timeout(Duration::from_secs(5));
    let variable = VariableName::parse("API_TOKEN")?;
    let session = SessionId::parse("session-1")?;
    let key = IdempotencyKey::for_attempt(&AttemptId::parse(ATTEMPT)?);

    let lease = adapter
        .bind(&secret_ref, version, &variable, &session, &key)
        .await
        .map_err(|reason| format!("bind failed: {reason:?}"))?;
    assert_eq!(lease.as_str(), "lease-1");

    let environment = bindings.environment();
    assert_eq!(environment.len(), 1);
    let sentinel = environment[0].1.as_str().to_owned();
    assert_ne!(sentinel, REAL);
    assert!(substitution.covers(HOST, 443));
    assert!(!substitution.covers("other.example.com", 443));

    // A repeat of the same attempt answers the same and registers nothing more.
    let again = adapter
        .bind(&secret_ref, version, &variable, &session, &key)
        .await
        .map_err(|reason| format!("repeat failed: {reason:?}"))?;
    assert_eq!(again, lease);
    assert_eq!(bindings.environment().len(), 1);
    assert_eq!(bindings.environment()[0].1.as_str(), sentinel);

    // The same key for another variable is refused, not bound.
    let other = VariableName::parse("OTHER_TOKEN")?;
    let refused = adapter.bind(&secret_ref, version, &other, &session, &key).await;
    assert_eq!(refused.err(), Some(UseFailureReason::LeaseUnavailable));
    assert_eq!(bindings.environment().len(), 1);

    task.abort();
    Ok(())
}

#[tokio::test]
async fn a_missing_secret_and_a_foreign_session_fail_without_binding() -> TestResult<()> {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;

    let store = InMemorySecretStore::default();
    let substitution = SecretSubstitution::new(Arc::new(SentinelRegistry::new()));
    let hosts = InjectHosts::new(vec![DomainPattern::new(HOST)?])?;
    let bindings = Arc::new(RuntimeBindings::new(substitution, hosts));
    let responder = Arc::new(VaultBindingResponder::new(
        Arc::clone(&bindings),
        CredentialStoreSource::new(store),
        BindTarget::new("session-1", LeaseId::new("lease-1")),
    ));
    let task = responder
        .start(client.clone())
        .await
        .map_err(|error| error.to_string())?;

    let adapter = NatsSandboxBinding::new(client).with_timeout(Duration::from_millis(750));
    let variable = VariableName::parse("API_TOKEN")?;
    let secret_ref = trogon_agent_vault_domain::domain::SecretRef::parse(format!("vault-item/{ITEM}"))?;
    let key = IdempotencyKey::for_attempt(&AttemptId::parse(OTHER_ATTEMPT)?);

    let missing = adapter
        .bind(
            &secret_ref,
            SecretVersion::FIRST,
            &variable,
            &SessionId::parse("session-1")?,
            &key,
        )
        .await;
    assert_eq!(missing.err(), Some(UseFailureReason::SecretUnavailable));

    // No proxy owns this session, so nobody answers and the adapter times out.
    let foreign = adapter
        .bind(
            &secret_ref,
            SecretVersion::FIRST,
            &variable,
            &SessionId::parse("session-2")?,
            &key,
        )
        .await;
    assert_eq!(foreign.err(), Some(UseFailureReason::LeaseUnavailable));
    assert!(bindings.environment().is_empty());

    task.abort();
    Ok(())
}
