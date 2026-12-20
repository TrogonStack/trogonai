//! The whole path over a real NATS server: the vault's bind request, the lease's runtime environment a worker reads
//! to start a command, and what the proxy forwards for a request carrying the sentinel.

use std::sync::Arc;
use std::time::Duration;

use trogon_agent_vault_domain::domain::{AttemptId, IdempotencyKey, ItemId, SessionId, VariableName};
use trogon_agent_vault_service::adapters::sandbox_binding::NatsSandboxBinding;
use trogon_agent_vault_service::plaintext::Plaintext;
use trogon_agent_vault_service::ports::{SandboxBindingProcessor, VaultSecretStore};
use trogon_agent_vault_service::secret_store::CredentialSecretStore;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{DomainPattern, InjectHosts, LeaseId};
use trogon_sandbox_protocol::{SentinelRegistry, fetch_runtime_environment};
use trogon_secret_store::InMemorySecretStore;

use super::{BindTarget, CredentialStoreSource, VaultBindingResponder};
use crate::runtime_binding::RuntimeBindings;
use crate::runtime_environment::RuntimeEnvironmentResponder;
use crate::secret_substitution::SecretSubstitution;
use crate::tls_target::TlsTarget;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const HOST: &str = "api.example.com";
const REAL: &str = "sk-live-0123456789abcdef";
const ITEM: &str = "0194f1c2-7a3b-7c10-8d55-1f2a3b4c5d6e";
const ATTEMPT: &str = "0194f1c2-7a3b-7c10-8d55-1f2a3b4c5d6f";

fn forwarded(substitution: &SecretSubstitution, host: &str, body: &str) -> Result<String, Box<dyn std::error::Error>> {
    let scope = substitution
        .scope_for(&TlsTarget::new(host, 443))
        .ok_or("expected a scope")?;
    let mut scanner = scope.scanner();
    let mut out = Vec::new();
    scanner.feed(body.as_bytes(), &mut out);
    scanner.finish(&mut out);
    Ok(String::from_utf8(out)?)
}

#[tokio::test]
async fn a_bind_reaches_the_runtime_environment_and_the_sentinel_is_substituted_at_the_inject_host_only() -> TestResult
{
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;

    let store = InMemorySecretStore::default();
    let (secret_ref, _) = CredentialSecretStore::new(store.clone())
        .write_new(&ItemId::parse(ITEM)?, &Plaintext::new(REAL.to_owned()))
        .await?;

    let substitution = SecretSubstitution::new(Arc::new(SentinelRegistry::new()));
    let bindings = Arc::new(RuntimeBindings::new(
        substitution.clone(),
        InjectHosts::new(vec![DomainPattern::new(HOST)?])?,
    ));
    let lease = LeaseId::new("lease-1");
    let bind_task = Arc::new(VaultBindingResponder::new(
        Arc::clone(&bindings),
        CredentialStoreSource::new(store),
        BindTarget::new("session-1", lease.clone()),
    ))
    .start(client.clone())
    .await
    .map_err(|error| error.to_string())?;
    let environment_task = RuntimeEnvironmentResponder::new(Arc::clone(&bindings), lease.clone())
        .start(client.clone())
        .await
        .map_err(|error| error.to_string())?;

    // Before any bind a command gets nothing extra.
    let before = fetch_runtime_environment(&client, &lease, Duration::from_secs(5)).await?;
    assert!(before.is_empty());

    let adapter = NatsSandboxBinding::new(client.clone()).with_timeout(Duration::from_secs(5));
    adapter
        .bind(
            &secret_ref,
            &VariableName::parse("API_TOKEN")?,
            &SessionId::parse("session-1")?,
            &IdempotencyKey::for_attempt(&AttemptId::parse(ATTEMPT)?),
        )
        .await
        .map_err(|reason| format!("bind failed: {reason:?}"))?;

    let env = fetch_runtime_environment(&client, &lease, Duration::from_secs(5))
        .await?
        .into_env();
    assert_eq!(env.len(), 1);
    let (variable, sentinel) = &env[0];
    assert_eq!(variable, "API_TOKEN");
    assert_ne!(sentinel, REAL);
    assert!(!format!("{env:?}").contains(REAL));

    let body = format!("token={sentinel}");
    assert_eq!(forwarded(&substitution, HOST, &body)?, format!("token={REAL}"));
    assert!(!substitution.covers("other.example.net", 443));

    bind_task.abort();
    environment_task.abort();
    Ok(())
}

#[tokio::test]
async fn a_lease_nobody_serves_has_an_empty_runtime_environment() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let env = fetch_runtime_environment(&client, &LeaseId::new("lease-9"), Duration::from_secs(5)).await?;
    assert!(env.is_empty());
    Ok(())
}
