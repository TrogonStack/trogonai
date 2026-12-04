//! A targeted cleanup runs only with the authority of a signature made for exactly the request: its subject, its
//! body, and the lease, worker, attempt and epoch it names. Every scope here comes from a real signature checked by a
//! real verifier.

use std::time::SystemTime;

use serde_json::json;
use trogon_sandbox_contract::{
    DispatchAttemptId, LeaseEpoch, LeaseId, ProviderCleanupRequest, ProviderCleanupResponse, ProviderKind, TenantId,
    WorkerId,
};
use trogon_sandbox_protocol::{
    DispatchSigner, DispatchVerifier, EnforcementMode, INVALID_CLEANUP_SCOPE, VerbScope, VerifiedVerbScope,
    cleanup_authority, refused_cleanup, subjects,
};

type Boxed<T> = Result<T, Box<dyn std::error::Error>>;
type TestResult = Boxed<()>;

const WORKER: &str = "worker-1";

struct Assignment {
    lease: &'static str,
    worker: &'static str,
    attempt: &'static str,
    epoch: u64,
}

const LIVE: Assignment = Assignment {
    lease: "lease-1",
    worker: WORKER,
    attempt: "attempt-a",
    epoch: 1,
};

fn request(assignment: &Assignment) -> Boxed<(ProviderCleanupRequest, Vec<u8>)> {
    let body = serde_json::to_vec(&json!({
        "identity": {
            "lease_id": assignment.lease,
            "provider": "vercel",
            "target": {"worker_id": assignment.worker, "attempt_id": assignment.attempt, "epoch": assignment.epoch},
        },
        "intent": "release",
    }))?;
    Ok((serde_json::from_slice(&body)?, body))
}

fn scope(assignment: &Assignment) -> Boxed<VerbScope> {
    Ok(VerbScope {
        tenant: TenantId::new("tenant-1")?,
        lease_id: LeaseId::new(assignment.lease),
        worker_id: Some(WorkerId::new(assignment.worker)?),
        attempt_id: Some(DispatchAttemptId::new(assignment.attempt)?),
        epoch: Some(LeaseEpoch::new(assignment.epoch)?),
    })
}

fn subject() -> Boxed<String> {
    Ok(subjects::worker_cleanup(ProviderKind::Vercel, &WorkerId::new(WORKER)?))
}

/// A cleanup for `assignment`, signed and verified for exactly it, with what the verifier admitted.
fn verified(assignment: &Assignment) -> Boxed<(VerifiedVerbScope, ProviderCleanupRequest, Vec<u8>)> {
    let signer = DispatchSigner::new("k1", [7; 32]);
    let verifier =
        DispatchVerifier::new(EnforcementMode::Require).with_key(signer.key_id(), &signer.public_key_b64())?;
    let (request, body) = request(assignment)?;
    let header = signer.sign_verb(&subject()?, &body, &scope(assignment)?)?;
    let verified = verifier.verify_verb_scope(&subject()?, &header, &body, false, SystemTime::now())?;
    Ok((verified, request, body))
}

#[test]
fn a_cleanup_signed_for_exactly_its_request_is_authorized_with_its_tenant() -> TestResult {
    let (verified, request, body) = verified(&LIVE)?;

    let authority = cleanup_authority(Some(verified), &subject()?, &body, &request).ok_or("refused")?;

    assert_eq!(authority, scope(&LIVE)?);
    assert_eq!(authority.tenant.as_str(), "tenant-1");
    Ok(())
}

#[test]
fn an_unsigned_cleanup_has_no_authority() -> TestResult {
    let (request, body) = request(&LIVE)?;

    assert_eq!(cleanup_authority(None, &subject()?, &body, &request), None);
    Ok(())
}

#[test]
fn a_signature_for_another_subject_or_body_grants_nothing() -> TestResult {
    let other_subject = subjects::worker_cleanup(ProviderKind::Vercel, &WorkerId::new("worker-2")?);
    let (_, other_body) = request_with_intent("purge")?;

    let (verified_once, request, body) = verified(&LIVE)?;
    assert_eq!(
        cleanup_authority(Some(verified_once), &other_subject, &body, &request),
        None,
        "another subject"
    );
    let (verified_twice, request, _) = verified(&LIVE)?;
    assert_eq!(
        cleanup_authority(Some(verified_twice), &subject()?, &other_body, &request),
        None,
        "another body"
    );
    Ok(())
}

/// The signature covers a real request, but the request the worker would act on names another assignment, so each of
/// lease, worker, attempt and epoch is checked by the authority itself, not only by the verifier.
#[test]
fn a_signature_for_another_assignment_grants_nothing() -> TestResult {
    let others = [
        Assignment {
            lease: "lease-2",
            ..LIVE
        },
        Assignment {
            worker: "worker-2",
            ..LIVE
        },
        Assignment {
            attempt: "attempt-b",
            ..LIVE
        },
        Assignment { epoch: 2, ..LIVE },
    ];
    for other in &others {
        let (verified, _, body) = verified(other)?;
        let (request, _) = request(&LIVE)?;

        assert_eq!(
            cleanup_authority(Some(verified), &subject()?, &body, &request),
            None,
            "signed for {} {} {} {}",
            other.lease,
            other.worker,
            other.attempt,
            other.epoch
        );
    }
    Ok(())
}

#[test]
fn a_refused_cleanup_fails_for_its_own_identity() -> TestResult {
    let (request, _) = request(&LIVE)?;

    match refused_cleanup(&request) {
        ProviderCleanupResponse::Failed { identity, message } => {
            assert_eq!(identity, request.identity);
            assert_eq!(message, INVALID_CLEANUP_SCOPE);
        }
        other => return Err(format!("not a failure: {other:?}").into()),
    }
    Ok(())
}

fn request_with_intent(intent: &str) -> Boxed<(ProviderCleanupRequest, Vec<u8>)> {
    let (_, body) = request(&LIVE)?;
    let mut value: serde_json::Value = serde_json::from_slice(&body)?;
    value["intent"] = json!(intent);
    let body = serde_json::to_vec(&value)?;
    Ok((serde_json::from_slice(&body)?, body))
}
