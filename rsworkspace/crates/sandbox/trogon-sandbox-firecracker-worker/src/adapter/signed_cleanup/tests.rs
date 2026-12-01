//! A targeted cleanup runs only with a signature made for exactly the attempt it names, and for the tenant that leased
//! it. Any other is refused and leaves the attempt as it was. Every scope here comes from a real signature checked by
//! a real verifier.

use std::sync::Arc;
use std::time::SystemTime;

use trogon_sandbox_contract::{
    CancelIntent, DispatchAttemptId, DispatchTarget, LeaseAttemptIdentity, LeaseEpoch, LeaseId, ProviderCleanupRequest,
    ProviderCleanupResponse, ProviderKind, TenantId,
};
use trogon_sandbox_oci::OciImageRef;
use trogon_sandbox_protocol::{
    AttemptPhase, DispatchSigner, DispatchVerifier, EnforcementMode, INVALID_CLEANUP_SCOPE, VerbScope,
    VerifiedVerbScope, subjects,
};

use crate::FirecrackerConfig;
use crate::adapter::FirecrackerProvider;
use crate::adapter::test_support::TestResult;
use crate::config::{BaseRootfs, FirecrackerBinary, KernelImage, StateDir};
use crate::process::DirectLauncher;

const LEASE: &str = "signed";
const ATTEMPT: &str = "attempt-a";
/// The tenant the fixture request leases for.
const TENANT: &str = "t";

type Boxed<T> = Result<T, Box<dyn std::error::Error>>;

/// A provider holding `LEASE`'s `ATTEMPT` for `TENANT` in its ledger, failed before any VM was made.
async fn attempted(state: &std::path::Path) -> Boxed<(FirecrackerProvider, LeaseAttemptIdentity)> {
    let mut config = FirecrackerConfig::new(
        FirecrackerBinary::new("false"),
        KernelImage::new("/k"),
        BaseRootfs::new(state.join("base")),
        StateDir::new(state),
    );
    config.default_image = OciImageRef::parse_unqualified("guest:1");
    let launcher = Arc::new(DirectLauncher::new(config.binary.clone()));
    let provider = FirecrackerProvider::new(config, launcher)?;
    let identity = attempt_identity(&provider, ATTEMPT).await?;
    let ledger = provider.dispatch_ledger().await?;
    let failed = ledger
        .dispatch(&identity, &TenantId::new(TENANT)?, || async {
            provider.resources.begin(&identity).await?;
            Err::<trogon_sandbox_contract::ProviderLease, _>(anyhow::anyhow!("refused before any VM was made"))
        })
        .await;
    assert!(failed.is_err(), "{failed:?}");
    Ok((provider, identity))
}

async fn attempt_identity(provider: &FirecrackerProvider, attempt: &str) -> Boxed<LeaseAttemptIdentity> {
    Ok(LeaseAttemptIdentity {
        lease_id: LeaseId::new(LEASE),
        provider: ProviderKind::Firecracker,
        target: DispatchTarget {
            worker_id: provider.dispatch_ledger().await?.worker_id().clone(),
            attempt_id: DispatchAttemptId::new(attempt)?,
            epoch: Some(LeaseEpoch::new(1)?),
        },
    })
}

/// The release of `identity`, with its cleanup subject, body and the scope its signature for `tenant` verifies to.
fn signed(identity: &LeaseAttemptIdentity, tenant: &str) -> Boxed<(String, Vec<u8>, VerifiedVerbScope)> {
    let request = ProviderCleanupRequest {
        identity: identity.clone(),
        intent: CancelIntent::Release,
    };
    let subject = subjects::worker_cleanup(ProviderKind::Firecracker, &identity.target.worker_id);
    let body = serde_json::to_vec(&request)?;
    let scope = VerbScope {
        tenant: TenantId::new(tenant)?,
        lease_id: identity.lease_id.clone(),
        worker_id: Some(identity.target.worker_id.clone()),
        attempt_id: Some(identity.target.attempt_id.clone()),
        epoch: identity.target.epoch,
    };
    let signer = DispatchSigner::new("k1", [7; 32]);
    let verifier =
        DispatchVerifier::new(EnforcementMode::Require).with_key(signer.key_id(), &signer.public_key_b64())?;
    let header = signer.sign_verb(&subject, &body, &scope)?;
    let verified = verifier.verify_verb_scope(&subject, &header, &body, false, SystemTime::now())?;
    Ok((subject, body, verified))
}

async fn phase(provider: &FirecrackerProvider) -> Boxed<AttemptPhase> {
    let states = provider.dispatch_ledger().await?.try_states().await?;
    Ok(states.first().ok_or("no attempt")?.phase)
}

/// Answers `body` on `subject` with `scope`, asserts it was refused, and that the attempt is as it was.
async fn assert_refused(
    provider: &FirecrackerProvider,
    subject: &str,
    body: &[u8],
    scope: Option<VerifiedVerbScope>,
) -> TestResult {
    let before = phase(provider).await?;
    let response = provider.answer_cleanup(subject, body, scope).await?;
    assert!(
        matches!(&response, ProviderCleanupResponse::Failed { message, .. } if message == INVALID_CLEANUP_SCOPE),
        "{response:?}"
    );
    assert_eq!(phase(provider).await?, before);
    Ok(())
}

#[tokio::test]
async fn an_exactly_signed_cleanup_is_confirmed() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let (provider, identity) = attempted(tmp.path()).await?;
    let (subject, body, scope) = signed(&identity, TENANT)?;

    let response = provider.answer_cleanup(&subject, &body, Some(scope)).await?;

    assert!(
        matches!(response, ProviderCleanupResponse::Cleaned { .. }),
        "{response:?}"
    );
    Ok(())
}

#[tokio::test]
async fn an_unsigned_cleanup_is_refused() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let (provider, identity) = attempted(tmp.path()).await?;
    let (subject, body, _) = signed(&identity, TENANT)?;

    assert_refused(&provider, &subject, &body, None).await
}

/// A signature is good only for the cleanup it was made for: one made for another attempt does not carry over.
#[tokio::test]
async fn a_cleanup_carrying_another_attempts_signature_is_refused() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let (provider, identity) = attempted(tmp.path()).await?;
    let (subject, body, _) = signed(&identity, TENANT)?;
    let (_, _, other) = signed(&attempt_identity(&provider, "attempt-other").await?, TENANT)?;

    assert_refused(&provider, &subject, &body, Some(other)).await
}

#[tokio::test]
async fn a_cleanup_signed_for_another_tenant_is_refused() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let (provider, identity) = attempted(tmp.path()).await?;
    let (subject, body, scope) = signed(&identity, "another-tenant")?;

    assert_refused(&provider, &subject, &body, Some(scope)).await
}

#[tokio::test]
async fn an_undecodable_cleanup_is_an_error() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let (provider, identity) = attempted(tmp.path()).await?;
    let (subject, _, _) = signed(&identity, TENANT)?;

    assert!(provider.answer_cleanup(&subject, b"{", None).await.is_err());
    Ok(())
}
