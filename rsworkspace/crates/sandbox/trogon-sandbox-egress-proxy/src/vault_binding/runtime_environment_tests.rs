//! The whole path over a real NATS server: the vault's bind request, the lease's runtime environment a worker reads
//! to start a command, and what the proxy forwards for a request carrying the sentinel.

use std::sync::Arc;
use std::time::Duration;

use buffa::Message as _;
use trogon_agent_vault_domain::domain::{AttemptId, IdempotencyKey, ItemId, SessionId, VariableName};
use trogon_agent_vault_service::adapters::sandbox_binding::NatsSandboxBinding;
use trogon_agent_vault_service::plaintext::Plaintext;
use trogon_agent_vault_service::ports::{SandboxBindingProcessor, VaultSecretStore};
use trogon_agent_vault_service::secret_store::CredentialSecretStore;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{DomainPattern, InjectHosts, LeaseId};
use trogon_sandbox_protocol::{SentinelRegistry, fetch_runtime_environment};
use trogon_secret_store::InMemorySecretStore;
use trogonai_proto::agent_vault::processor_v1alpha1 as proto;

use super::{BindTarget, CredentialStoreSource, VaultBindingResponder};
use crate::runtime_binding::RuntimeBindings;
use crate::runtime_environment::RuntimeEnvironmentResponder;
use crate::secret_substitution::SecretSubstitution;
use crate::tls_target::TlsTarget;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const HOST: &str = "api.example.com";
const REAL: &str = "sk-live-0123456789abcdef";
const ITEM: &str = "itm_0194f1c2-7a3b-7c10-8d55-1f2a3b4c5d6e";
const ATTEMPT: &str = "att_0194f1c2-7a3b-7c10-8d55-1f2a3b4c5d6f";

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
    let (secret_ref, version) = CredentialSecretStore::new(store.clone())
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
            version,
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

const ROTATED: &str = "sk-live-fedcba9876543210";
const SECOND_ATTEMPT: &str = "att_0194f1c2-7a3b-7c10-8d55-1f2a3b4c5d70";

fn bind_request(secret_ref: &str, version: u32, variable: &str, key: &str) -> Vec<u8> {
    proto::SandboxBindRequest {
        secret_ref: secret_ref.to_owned(),
        variable_name: variable.to_owned(),
        session_id: "session-1".to_owned(),
        idempotency_key: key.to_owned(),
        secret_version: version,
    }
    .encode_to_vec()
}

#[tokio::test]
async fn a_bind_reads_the_exact_version_it_names_after_the_secret_was_rotated() -> TestResult {
    let store = InMemorySecretStore::default();
    let vault_store = CredentialSecretStore::new(store.clone());
    let (secret_ref, first) = vault_store
        .write_new(&ItemId::parse(ITEM)?, &Plaintext::new(REAL.to_owned()))
        .await?;
    let second = vault_store
        .write_version(&secret_ref, first, &Plaintext::new(ROTATED.to_owned()))
        .await?;
    assert_ne!(first.get(), second.get());

    let substitution = SecretSubstitution::new(Arc::new(SentinelRegistry::new()));
    let bindings = Arc::new(RuntimeBindings::new(
        substitution.clone(),
        InjectHosts::new(vec![DomainPattern::new(HOST)?])?,
    ));
    let responder = VaultBindingResponder::new(
        Arc::clone(&bindings),
        CredentialStoreSource::new(store),
        BindTarget::new("session-1", LeaseId::new("lease-1")),
    );
    for (version, variable, key) in [(first, "OLD_TOKEN", ATTEMPT), (second, "NEW_TOKEN", SECOND_ATTEMPT)] {
        let reply = responder
            .handle(&bind_request(secret_ref.as_str(), version.get(), variable, key))
            .await
            .ok_or("no reply")?;
        let reply = proto::SandboxBindReply::decode_from_slice(&reply)?;
        assert!(matches!(
            reply.outcome,
            Some(trogonai_proto::agent_vault::SandboxBindReplyCase::Bound(_))
        ));
    }
    let environment = bindings.environment();
    let sentinel = |name: &str| {
        environment
            .iter()
            .find(|(variable, _)| variable == name)
            .map(|(_, sentinel)| sentinel.as_str().to_owned())
    };
    let old = sentinel("OLD_TOKEN").ok_or("no old sentinel")?;
    let new = sentinel("NEW_TOKEN").ok_or("no new sentinel")?;
    assert_eq!(forwarded(&substitution, HOST, &old)?, REAL);
    assert_eq!(forwarded(&substitution, HOST, &new)?, ROTATED);

    // A version the store never wrote is a missing secret, not the nearest one.
    let reply = responder
        .handle(&bind_request(
            secret_ref.as_str(),
            99,
            "GONE_TOKEN",
            "att_0194f1c2-7a3b-7c10-8d55-1f2a3b4c5d71",
        ))
        .await
        .ok_or("no reply")?;
    let reply = proto::SandboxBindReply::decode_from_slice(&reply)?;
    assert!(matches!(
        reply.outcome,
        Some(trogonai_proto::agent_vault::SandboxBindReplyCase::Failed(_))
    ));
    assert!(sentinel("GONE_TOKEN").is_none());
    Ok(())
}
