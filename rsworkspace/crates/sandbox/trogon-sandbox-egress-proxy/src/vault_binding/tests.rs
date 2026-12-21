use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use trogon_sandbox_contract::{DomainPattern, InjectHosts};
use trogon_sandbox_protocol::SentinelRegistry;

use super::*;
use crate::secret_substitution::SecretSubstitution;
use crate::tls_target::TlsTarget;

type TestResult<T> = Result<T, Box<dyn std::error::Error>>;

const SESSION: &str = "session-1";
const REAL: &str = "sk-live-0123456789abcdef";

/// A source that counts its reads and returns one fixed value.
struct Counting {
    reads: Arc<AtomicUsize>,
    versions: Arc<std::sync::Mutex<Vec<u32>>>,
    outcome: Result<&'static str, SecretSourceError>,
}

#[async_trait]
impl SecretValueSource for Counting {
    async fn resolve(&self, _secret_ref: &str, secret_version: u32) -> Result<RealValue, SecretSourceError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut versions) = self.versions.lock() {
            versions.push(secret_version);
        }
        self.outcome.map(|value| RealValue::new(value.to_owned()))
    }
}

struct Fixture {
    responder: VaultBindingResponder<Counting>,
    reads: Arc<AtomicUsize>,
    bindings: Arc<RuntimeBindings>,
    substitution: SecretSubstitution,
}

fn fixture(outcome: Result<&'static str, SecretSourceError>) -> TestResult<Fixture> {
    let substitution = SecretSubstitution::new(Arc::new(SentinelRegistry::new()));
    let hosts = InjectHosts::new(vec![DomainPattern::new("api.example.com")?])?;
    let bindings = Arc::new(RuntimeBindings::new(substitution.clone(), hosts));
    let reads = Arc::new(AtomicUsize::new(0));
    let source = Counting {
        reads: Arc::clone(&reads),
        versions: Arc::default(),
        outcome,
    };
    let target = BindTarget::new(SESSION, LeaseId::new("lease-1"));
    Ok(Fixture {
        responder: VaultBindingResponder::new(Arc::clone(&bindings), source, target),
        reads,
        bindings,
        substitution,
    })
}

fn responder(
    outcome: Result<&'static str, SecretSourceError>,
) -> TestResult<(VaultBindingResponder<Counting>, Arc<AtomicUsize>)> {
    let fixture = fixture(outcome)?;
    Ok((fixture.responder, fixture.reads))
}

fn request(session: &str, key: &str) -> Vec<u8> {
    proto::SandboxBindRequest {
        secret_ref: "vault-item/a".to_owned(),
        variable_name: "API_TOKEN".to_owned(),
        session_id: session.to_owned(),
        idempotency_key: key.to_owned(),
        secret_version: 1,
    }
    .encode_to_vec()
}

fn outcome(reply: &[u8]) -> TestResult<SandboxBindReplyCase> {
    proto::SandboxBindReply::decode_from_slice(reply)?
        .outcome
        .ok_or_else(|| "reply has no outcome".into())
}

#[tokio::test]
async fn the_owner_binds_and_names_its_lease() -> TestResult<()> {
    let (responder, _) = responder(Ok(REAL))?;
    let reply = responder.handle(&request(SESSION, "key-1")).await.ok_or("no reply")?;
    match outcome(&reply)? {
        SandboxBindReplyCase::Bound(bound) => assert_eq!(bound.lease_id, "lease-1"),
        SandboxBindReplyCase::Failed(_) => return Err("expected a bound reply".into()),
    }
    Ok(())
}

#[tokio::test]
async fn the_requested_secret_version_reaches_the_source() -> TestResult<()> {
    let substitution = SecretSubstitution::new(Arc::new(SentinelRegistry::new()));
    let hosts = InjectHosts::new(vec![DomainPattern::new("api.example.com")?])?;
    let bindings = Arc::new(RuntimeBindings::new(substitution, hosts));
    let versions = Arc::new(std::sync::Mutex::new(Vec::new()));
    let source = Counting {
        reads: Arc::default(),
        versions: Arc::clone(&versions),
        outcome: Ok(REAL),
    };
    let responder = VaultBindingResponder::new(bindings, source, BindTarget::new(SESSION, LeaseId::new("lease-1")));
    let payload = proto::SandboxBindRequest {
        secret_ref: "vault-item/a".to_owned(),
        variable_name: "API_TOKEN".to_owned(),
        session_id: SESSION.to_owned(),
        idempotency_key: "key-1".to_owned(),
        secret_version: 2000,
    }
    .encode_to_vec();
    let reply = responder.handle(&payload).await.ok_or("no reply")?;
    assert!(matches!(outcome(&reply)?, SandboxBindReplyCase::Bound(_)));
    assert_eq!(*versions.lock().map_err(|_| "poisoned")?, vec![2000]);
    Ok(())
}

#[tokio::test]
async fn another_session_gets_no_reply() -> TestResult<()> {
    let (responder, reads) = responder(Ok(REAL))?;
    assert!(responder.handle(&request("other", "key-1")).await.is_none());
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn a_repeat_reads_the_secret_once() -> TestResult<()> {
    let (responder, reads) = responder(Ok(REAL))?;
    let first = responder.handle(&request(SESSION, "key-1")).await;
    let second = responder.handle(&request(SESSION, "key-1")).await;
    assert_eq!(first, second);
    assert_eq!(reads.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn an_unreadable_secret_fails_as_secret_unavailable() -> TestResult<()> {
    for error in [SecretSourceError::NotFound, SecretSourceError::Unavailable] {
        let (responder, _) = responder(Err(error))?;
        let reply = responder.handle(&request(SESSION, "key-1")).await.ok_or("no reply")?;
        match outcome(&reply)? {
            SandboxBindReplyCase::Failed(failed) => assert_eq!(
                failed.reason,
                VaultUseFailureReason::VAULT_USE_FAILURE_REASON_SECRET_UNAVAILABLE
            ),
            SandboxBindReplyCase::Bound(_) => return Err("expected a failure".into()),
        }
    }
    Ok(())
}

#[tokio::test]
async fn a_malformed_request_fails_as_lease_unavailable() -> TestResult<()> {
    let (responder, reads) = responder(Ok(REAL))?;
    let empty_variable = proto::SandboxBindRequest {
        secret_ref: "vault-item/a".to_owned(),
        variable_name: String::new(),
        session_id: SESSION.to_owned(),
        idempotency_key: "key-1".to_owned(),
        secret_version: 1,
    }
    .encode_to_vec();
    let no_version = proto::SandboxBindRequest {
        secret_ref: "vault-item/a".to_owned(),
        variable_name: "API_TOKEN".to_owned(),
        session_id: SESSION.to_owned(),
        idempotency_key: "key-1".to_owned(),
        secret_version: 0,
    }
    .encode_to_vec();
    for payload in [empty_variable, no_version, vec![0xff, 0xff, 0xff]] {
        let reply = responder.handle(&payload).await.ok_or("no reply")?;
        match outcome(&reply)? {
            SandboxBindReplyCase::Failed(failed) => assert_eq!(
                failed.reason,
                VaultUseFailureReason::VAULT_USE_FAILURE_REASON_LEASE_UNAVAILABLE
            ),
            SandboxBindReplyCase::Bound(_) => return Err("expected a failure".into()),
        }
    }
    assert_eq!(reads.load(Ordering::SeqCst), 0);
    Ok(())
}

#[tokio::test]
async fn a_bound_sentinel_is_replaced_with_the_real_value_on_the_wire() -> TestResult<()> {
    let Fixture {
        responder,
        bindings,
        substitution,
        ..
    } = fixture(Ok(REAL))?;
    responder.handle(&request(SESSION, "key-1")).await.ok_or("no reply")?;
    let environment = bindings.environment();
    let (name, sentinel) = environment.first().ok_or("no binding")?;
    assert_eq!(name, "API_TOKEN");

    let scope = substitution
        .scope_for(&TlsTarget::new("api.example.com", 443))
        .ok_or("expected a scope")?;
    let mut scanner = scope.scanner();
    let mut out = Vec::new();
    scanner.feed(format!("Bearer {}", sentinel.as_str()).as_bytes(), &mut out);
    scanner.finish(&mut out);
    assert_eq!(String::from_utf8(out)?, format!("Bearer {REAL}"));
    Ok(())
}
