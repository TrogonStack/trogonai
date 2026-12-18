use std::time::{Duration, SystemTime};

use trogon_sandbox_contract::{LeaseId, TenantId, WorkerId};

use super::*;
use crate::{EnforcementMode, VerbScope, VerifiedVerbScope};

type TestResult = Result<(), Box<dyn std::error::Error>>;

const ROUTE: &str = "sandbox.provider.local_docker.worker.w1.command_readiness.l1";

fn captured(lease: &str, worker: Option<&str>) -> Result<VerifiedVerbScope, Box<dyn std::error::Error>> {
    let now = SystemTime::now();
    Ok(VerifiedVerbScope {
        scope: VerbScope {
            tenant: TenantId::new("tenant")?,
            lease_id: LeaseId::new(lease),
            worker_id: worker.map(WorkerId::new).transpose()?,
            attempt_id: None,
            epoch: None,
        },
        subject: ROUTE.to_owned(),
        body_sha256: String::new(),
        expires_at: unix(now + Duration::from_secs(60)),
    })
}

#[test]
fn a_captured_scope_for_another_lease_than_its_subject_names_is_refused() -> TestResult {
    let verifier = DispatchVerifier::new(EnforcementMode::Off);
    let result = verifier.recheck_command_readiness_scope(&captured("l2", Some("w1"))?, SystemTime::now());
    assert!(matches!(result, Err(DispatchAuthError::LeaseMismatch)), "{result:?}");
    Ok(())
}

#[test]
fn a_captured_scope_for_another_worker_than_its_subject_names_is_refused() -> TestResult {
    let verifier = DispatchVerifier::new(EnforcementMode::Off);
    let other = verifier.recheck_command_readiness_scope(&captured("l1", Some("w9"))?, SystemTime::now());
    assert!(
        matches!(other, Err(DispatchAuthError::WrongWorker { ref expected, ref found }) if expected == "w1" && found == "w9"),
        "{other:?}"
    );
    let none = verifier.recheck_command_readiness_scope(&captured("l1", None)?, SystemTime::now());
    assert!(
        matches!(none, Err(DispatchAuthError::WrongWorker { ref expected, ref found }) if expected == "w1" && found.is_empty()),
        "{none:?}"
    );
    Ok(())
}

mod broadcast_refusals {
    use async_nats::HeaderMap;
    use serde_json::json;
    use trogon_sandbox_contract::{DispatchAttemptId, LeaseEpoch, LeaseId, TenantId, WorkerId};

    use super::TestResult;
    use crate::constants::AUTH_HEADER;
    use crate::{DispatchSigner, DispatchVerifier, EnforcementMode, OP_LEASE_DISPATCH, VerbScope};

    const LEASE: &str = "lease-moved";
    const SUBJECT: &str = "sandbox.provider.local_docker.run_command.lease-moved";

    fn signer() -> DispatchSigner {
        DispatchSigner::new("broadcast-key", [77; 32])
    }

    /// A worker that verified a dispatch of the lease to `target`, as `own_worker` when the dispatch named one.
    fn holding(
        target: serde_json::Value,
        own_worker: Option<&str>,
    ) -> Result<DispatchVerifier, Box<dyn std::error::Error>> {
        let signer = signer();
        let verifier =
            DispatchVerifier::new(EnforcementMode::Require).with_key(signer.key_id(), &signer.public_key_b64())?;
        let dispatch = serde_json::to_vec(&json!({
            "lease_id": LEASE,
            "request": {"tenant": "tenant"},
            "target": target,
        }))?;
        let signed = signer.sign_payload(&dispatch, OP_LEASE_DISPATCH)?;
        let own_worker = own_worker.map(WorkerId::new).transpose()?;
        verifier.decode::<serde_json::Value>(&signed, OP_LEASE_DISPATCH, own_worker.as_ref())?;
        Ok(verifier)
    }

    /// A worker that verified the lease's dispatch to `worker` as `attempt`.
    fn worker_holding(worker: &str, attempt: &str, epoch: u64) -> Result<DispatchVerifier, Box<dyn std::error::Error>> {
        holding(
            json!({"worker_id": worker, "attempt_id": attempt, "epoch": epoch}),
            Some(worker),
        )
    }

    /// A worker that verified the lease's dispatch as `attempt` without being named, as the broker dispatches to a
    /// provider's legacy workers.
    fn unnamed_worker_holding(attempt: &str) -> Result<DispatchVerifier, Box<dyn std::error::Error>> {
        holding(json!({"attempt_id": attempt}), None)
    }

    fn signed_request(
        worker: Option<&str>,
        attempt: &str,
        epoch: Option<u64>,
    ) -> Result<HeaderMap, Box<dyn std::error::Error>> {
        let scope = VerbScope {
            tenant: TenantId::new("tenant")?,
            lease_id: LeaseId::new(LEASE),
            worker_id: worker.map(WorkerId::new).transpose()?,
            attempt_id: Some(DispatchAttemptId::new(attempt)?),
            epoch: epoch.map(LeaseEpoch::new).transpose()?,
        };
        let mut headers = HeaderMap::new();
        headers.insert(AUTH_HEADER, signer().sign_verb(SUBJECT, b"{}", &scope)?.as_str());
        Ok(headers)
    }

    fn request_for(worker: &str, attempt: &str, epoch: u64) -> Result<HeaderMap, Box<dyn std::error::Error>> {
        signed_request(Some(worker), attempt, Some(epoch))
    }

    /// The lease first went to `w-old`, which kept its record of attempt `a1`, then moved to `w-new` as `a2`. Both
    /// workers hear the broadcast `run_command` signed for `w-new`. The broker takes the first reply, so only the
    /// owner may answer: a refusal from `w-old` would otherwise race the owner's real reply.
    #[test]
    fn only_the_owner_answers_a_broadcast_verb_another_worker_refuses() -> TestResult {
        let previous = worker_holding("w-old", "a1", 1)?;
        let owner = worker_holding("w-new", "a2", 2)?;
        let headers = request_for("w-new", "a2", 2)?;

        let silent = previous.screen_message(SUBJECT, Some(&headers), b"{}");
        assert!(matches!(silent, Err(None)), "the previous holder answered: {silent:?}");
        let admitted = owner.screen_message(SUBJECT, Some(&headers), b"{}");
        assert!(matches!(admitted, Ok(Some(_))), "{admitted:?}");
        Ok(())
    }

    #[test]
    fn the_owner_still_refuses_a_broadcast_verb_addressed_to_it() -> TestResult {
        let owner = worker_holding("w-new", "a2", 2)?;
        let stale = owner.screen_message(SUBJECT, Some(&request_for("w-new", "a1", 2)?), b"{}");
        assert!(
            matches!(&stale, Err(Some(refusal)) if refusal.code() == "dispatch_auth" && !refusal.message().is_empty()),
            "{stale:?}"
        );
        Ok(())
    }

    /// The lease went to a legacy worker as `a1` and then to another as `a2`, neither named. The broker only knows
    /// the live attempt, not its worker, so its verb names no worker. The former holder must not answer with a
    /// stale-attempt refusal that could beat the owner's real reply.
    #[test]
    fn a_former_holder_of_an_unnamed_dispatch_stays_silent_on_the_new_attempt() -> TestResult {
        let previous = unnamed_worker_holding("a1")?;
        let owner = unnamed_worker_holding("a2")?;
        let headers = signed_request(None, "a2", None)?;

        let silent = previous.screen_message(SUBJECT, Some(&headers), b"{}");
        assert!(matches!(silent, Err(None)), "the previous holder answered: {silent:?}");
        let admitted = owner.screen_message(SUBJECT, Some(&headers), b"{}");
        assert!(matches!(admitted, Ok(Some(_))), "{admitted:?}");
        Ok(())
    }

    #[test]
    fn a_worker_that_cannot_tell_who_the_verb_is_for_still_refuses() -> TestResult {
        let stranger = worker_holding("w-other", "a9", 1)?;
        let unsigned = stranger.screen_message(SUBJECT, None, b"{}");
        assert!(matches!(unsigned, Err(Some(_))), "{unsigned:?}");
        let fresh =
            DispatchVerifier::new(EnforcementMode::Require).with_key(signer().key_id(), &signer().public_key_b64())?;
        let mut forged = request_for("w-new", "a2", 2)?;
        forged.insert(AUTH_HEADER, "not an envelope");
        assert!(matches!(
            fresh.screen_message(SUBJECT, Some(&forged), b"{}"),
            Err(Some(_))
        ));
        Ok(())
    }
}
