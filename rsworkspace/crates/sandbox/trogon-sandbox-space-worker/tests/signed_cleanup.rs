//! A targeted cleanup runs only with a signature made for exactly the assignment it names, and for the tenant that
//! leased it. Any other is refused and leaves the attempt and its sandbox alone. Every scope here comes from a real
//! signature checked by a real verifier.

mod support;

use std::time::SystemTime;

use support::{Rig, TestResult, cleanup_request};
use trogon_sandbox_contract::{ProviderCleanupRequest, ProviderCleanupResponse, ProviderKind, TenantId, WorkerId};
use trogon_sandbox_protocol::{
    DispatchSigner, DispatchVerifier, EnforcementMode, INVALID_CLEANUP_SCOPE, VerbScope, VerifiedVerbScope, subjects,
};

const LEASE: &str = "lease-1";
const ATTEMPT: &str = "attempt-1";
/// The tenant the fixture dispatch leases for.
const TENANT: &str = "acme";

type Boxed<T> = Result<T, Box<dyn std::error::Error>>;

/// The release of `LEASE`'s `attempt`, with its subject, body and the scope its signature for `tenant` verifies to.
fn signed(rig: &Rig, attempt: &str, tenant: &str) -> Boxed<(String, Vec<u8>, VerifiedVerbScope)> {
    let request: ProviderCleanupRequest = cleanup_request(rig, LEASE, attempt, "release")?;
    let subject = subjects::worker_cleanup(ProviderKind::Space, &WorkerId::new(rig.worker())?);
    let body = serde_json::to_vec(&request)?;
    let target = &request.identity.target;
    let scope = VerbScope {
        tenant: TenantId::new(tenant)?,
        lease_id: request.identity.lease_id.clone(),
        worker_id: Some(target.worker_id.clone()),
        attempt_id: Some(target.attempt_id.clone()),
        epoch: target.epoch,
    };
    let signer = DispatchSigner::new("k1", [7; 32]);
    let verifier =
        DispatchVerifier::new(EnforcementMode::Require).with_key(signer.key_id(), &signer.public_key_b64())?;
    let header = signer.sign_verb(&subject, &body, &scope)?;
    let verified = verifier.verify_verb_scope(&subject, &header, &body, false, SystemTime::now())?;
    Ok((subject, body, verified))
}

fn refused(response: &ProviderCleanupResponse) -> bool {
    matches!(response, ProviderCleanupResponse::Failed { message, .. } if message == INVALID_CLEANUP_SCOPE)
}

/// The leased sandbox is still there and still held.
async fn untouched(rig: &Rig) -> TestResult {
    assert_eq!(rig.space.state().sandboxes.len(), 1);
    assert_eq!(rig.provider.heartbeat().await.capacity.current_leases, 1);
    Ok(())
}

#[tokio::test]
async fn an_exactly_signed_cleanup_deletes_the_sandbox() -> TestResult {
    let rig = Rig::start().await?;
    rig.lease_targeted(LEASE, ATTEMPT).await?;
    let (subject, body, scope) = signed(&rig, ATTEMPT, TENANT)?;

    let response = rig.provider.answer_cleanup(&subject, &body, Some(scope)).await?;

    assert!(
        matches!(response, ProviderCleanupResponse::Cleaned { .. }),
        "{response:?}"
    );
    assert!(rig.space.state().sandboxes.is_empty());
    Ok(())
}

#[tokio::test]
async fn an_unsigned_cleanup_is_refused() -> TestResult {
    let rig = Rig::start().await?;
    rig.lease_targeted(LEASE, ATTEMPT).await?;
    let (subject, body, _) = signed(&rig, ATTEMPT, TENANT)?;

    let response = rig.provider.answer_cleanup(&subject, &body, None).await?;

    assert!(refused(&response), "{response:?}");
    untouched(&rig).await
}

/// A signature is good only for the cleanup it was made for: one made for another attempt does not carry over.
#[tokio::test]
async fn a_cleanup_carrying_another_attempts_signature_is_refused() -> TestResult {
    let rig = Rig::start().await?;
    rig.lease_targeted(LEASE, ATTEMPT).await?;
    let (subject, body, _) = signed(&rig, ATTEMPT, TENANT)?;
    let (_, _, other) = signed(&rig, "attempt-other", TENANT)?;

    let response = rig.provider.answer_cleanup(&subject, &body, Some(other)).await?;

    assert!(refused(&response), "{response:?}");
    untouched(&rig).await
}

#[tokio::test]
async fn a_cleanup_signed_for_another_tenant_is_refused() -> TestResult {
    let rig = Rig::start().await?;
    rig.lease_targeted(LEASE, ATTEMPT).await?;
    let (subject, body, scope) = signed(&rig, ATTEMPT, "another-tenant")?;

    let response = rig.provider.answer_cleanup(&subject, &body, Some(scope)).await?;

    assert!(refused(&response), "{response:?}");
    untouched(&rig).await
}

#[tokio::test]
async fn an_undecodable_cleanup_is_an_error() -> TestResult {
    let rig = Rig::start().await?;
    let subject = subjects::worker_cleanup(ProviderKind::Space, &WorkerId::new(rig.worker())?);

    assert!(rig.provider.answer_cleanup(&subject, b"{", None).await.is_err());
    Ok(())
}
