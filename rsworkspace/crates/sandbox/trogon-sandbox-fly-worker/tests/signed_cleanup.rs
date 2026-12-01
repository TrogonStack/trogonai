//! A targeted cleanup runs only with a signature made for exactly the assignment it names, and for the tenant that
//! leased it. Any other is refused and leaves the attempt and its Machine alone. Every scope here comes from a real
//! signature checked by a real verifier.

mod support;

use std::time::SystemTime;

use support::*;
use trogon_sandbox_contract::{ProviderCleanupRequest, ProviderCleanupResponse, ProviderKind, TenantId};
use trogon_sandbox_protocol::{
    DispatchSigner, DispatchVerifier, EnforcementMode, INVALID_CLEANUP_SCOPE, VerbScope, VerifiedVerbScope, subjects,
};

const LEASE: &str = "signed";
const ATTEMPT: &str = "attempt-a";
/// The tenant the fixture dispatch leases for.
const TENANT: &str = "test";

/// An env holding `LEASE` through `ATTEMPT`'s Machine.
async fn leased() -> Boxed<Env> {
    let env = Env::start().await?;
    let dispatch = dispatch_payload(&env, LEASE, Some(ATTEMPT), request_json(), vec![])?;
    env.provider.lease_dispatch(&dispatch).await?;
    assert_eq!(env.fly.machines().len(), 1);
    Ok(env)
}

/// The release of `LEASE`'s `attempt`, with the cleanup subject it arrives on.
fn cleanup(env: &Env, attempt: &str) -> Boxed<(String, ProviderCleanupRequest)> {
    let subject = subjects::worker_cleanup(ProviderKind::Fly, env.provider.dispatch_ledger().worker_id());
    Ok((subject, cleanup_request(env, LEASE, attempt, "release")?))
}

/// `request` on `subject`, with its body and the scope its signature for `tenant` verifies to.
fn signed(subject: &str, request: &ProviderCleanupRequest, tenant: &str) -> Boxed<(Vec<u8>, VerifiedVerbScope)> {
    let body = serde_json::to_vec(request)?;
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
    let header = signer.sign_verb(subject, &body, &scope)?;
    let verified = verifier.verify_verb_scope(subject, &header, &body, false, SystemTime::now())?;
    Ok((body, verified))
}

fn refused(response: &ProviderCleanupResponse) -> bool {
    matches!(response, ProviderCleanupResponse::Failed { message, .. } if message == INVALID_CLEANUP_SCOPE)
}

#[tokio::test]
async fn an_exactly_signed_cleanup_destroys_the_machine() -> TestResult {
    let env = leased().await?;
    let (subject, request) = cleanup(&env, ATTEMPT)?;
    let (body, scope) = signed(&subject, &request, TENANT)?;

    let response = env.provider.answer_cleanup(&subject, &body, Some(scope)).await?;

    assert!(
        matches!(response, ProviderCleanupResponse::Cleaned { .. }),
        "{response:?}"
    );
    assert!(env.fly.machines().is_empty());
    Ok(())
}

#[tokio::test]
async fn an_unsigned_cleanup_is_refused() -> TestResult {
    let env = leased().await?;
    let (subject, request) = cleanup(&env, ATTEMPT)?;
    let body = serde_json::to_vec(&request)?;

    let response = env.provider.answer_cleanup(&subject, &body, None).await?;

    assert!(refused(&response), "{response:?}");
    assert!(env.fly.machines().len() == 1);
    Ok(())
}

/// A signature is good only for the cleanup it was made for: one made for another attempt does not carry over.
#[tokio::test]
async fn a_cleanup_carrying_another_attempts_signature_is_refused() -> TestResult {
    let env = leased().await?;
    let (subject, request) = cleanup(&env, ATTEMPT)?;
    let (body, _) = signed(&subject, &request, TENANT)?;
    let (_, other) = cleanup(&env, "attempt-other")?;
    let (_, other) = signed(&subject, &other, TENANT)?;

    let response = env.provider.answer_cleanup(&subject, &body, Some(other)).await?;

    assert!(refused(&response), "{response:?}");
    assert!(env.fly.machines().len() == 1);
    Ok(())
}

#[tokio::test]
async fn a_cleanup_signed_for_another_tenant_is_refused() -> TestResult {
    let env = leased().await?;
    let (subject, request) = cleanup(&env, ATTEMPT)?;
    let (body, scope) = signed(&subject, &request, "another-tenant")?;

    let response = env.provider.answer_cleanup(&subject, &body, Some(scope)).await?;

    assert!(refused(&response), "{response:?}");
    assert!(env.fly.machines().len() == 1);
    Ok(())
}

#[tokio::test]
async fn an_undecodable_cleanup_is_an_error() -> TestResult {
    let env = Env::start().await?;
    let (subject, _) = cleanup(&env, ATTEMPT)?;

    assert!(env.provider.answer_cleanup(&subject, b"{", None).await.is_err());
    Ok(())
}
