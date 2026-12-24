use super::*;
use anyhow::{Context, bail};
use prost::Message;

async fn offered(requirement: ProofRequirement) -> Result<Rig> {
    let rig = Rig::start(vec![requirement], 7).await?;
    assert_eq!(
        events(&rig.reopen::<100>().await?.process("proofs", 2).await?),
        ["WorkAuthorized", "TaskOffered"]
    );
    Ok(rig)
}

async fn submitted(requirement: ProofRequirement) -> Result<(Rig, Grant, ObjectPin)> {
    let mut rig = offered(requirement).await?;
    let worker = rig.bind::<100>("worker", "contributor").await?;
    assert_eq!(worker.send(&take("take", 1)).await?.event, "TaskLeased");
    let artifact: ObjectPin = rig.store.stage("proofs", b"candidate").await?.into();
    assert_eq!(
        worker.send(&submit("submit", 2, 1, &artifact)).await?.event,
        "WorkSubmitted"
    );
    let grants = rig.bind::<100>("grants", "coordinator").await?;
    Ok((rig, grants, artifact))
}

#[tokio::test]
async fn a_lost_upload_reply_is_recoverable_only_for_the_original_verified_generation() -> Result<()> {
    let mut rig = offered(requirement("task", 7, false)).await?;
    let worker = rig.bind::<100>("worker", "contributor").await?;
    let lease = take("take", 1);
    let leased = worker.send(&lease).await?;
    assert_eq!(leased.event, "TaskLeased");
    let bytes = vec![17; 300_000];
    let evidence = rig.store.stage("proofs", &bytes).await?;
    let pin: ObjectPin = evidence.clone().into();
    let mut short = pin.clone();
    short.generation = rig.store.stage("proofs", &bytes[..1024]).await?.generation;
    let before = rig.store.read("proofs").await?;
    assert!(worker.send(&submit("upload", 2, 1, &short)).await.is_err());
    assert_eq!(rig.store.read("proofs").await?, before);

    let upload = submit("upload", 2, 1, &pin);
    worker.lose_reply(&upload).await?;
    // The same subscription processes requests serially. This retry fences the lost reply.
    assert_eq!(worker.send(&lease).await?, leased);
    let prefix = rig.store.read("proofs").await?;
    assert_eq!(prefix.len(), before.len() + 1);
    rig.restart_writers().await?;
    let recovered = rig.reopen::<120>().await?.load("proofs").await?;
    let original = recovered.receipts.last().context("missing upload receipt")?;
    assert_eq!(original.event, "WorkSubmitted");
    assert_eq!(original.id, "upload");
    assert_eq!(recovered.pins.len(), 1);
    assert_eq!(recovered.pins.get(&pin.generation), Some(&pin));
    assert_eq!(rig.store.retrieve("proofs", &evidence).await?, bytes);

    let retry = rig.bind_as::<120>("retry", "worker", "contributor").await?;
    assert_eq!(&retry.send(&upload).await?, original);
    for data in [bytes.as_slice(), b"a different candidate"] {
        let other = rig.store.stage("proofs", data).await?;
        assert_ne!(other.generation, pin.generation);
        assert!(retry.send(&submit("upload", 2, 1, &other.into())).await.is_err());
    }
    assert_eq!(&retry.send(&upload).await?, original);
    assert_eq!(rig.store.read("proofs").await?, prefix);
    Ok(())
}

#[tokio::test]
async fn release_notes_survive_stale_timers_and_the_next_attempts_expiry() -> Result<()> {
    let mut rig = offered(requirement("task", 7, false)).await?;
    let worker = rig.bind::<100>("worker", "contributor").await?;
    assert_eq!(worker.send(&take("take", 1)).await?.event, "TaskLeased");
    let renewal = command(
        "renew",
        "task",
        2,
        Proof::RenewLease(RenewLease {
            generation: 1,
            expires_at: 130,
        }),
    );
    assert_eq!(worker.send(&renewal).await?.event, "TaskLeaseRenewed");
    let timer = rig.bind::<110>("timer", "coordinator").await?;
    let stale = command(
        "timer",
        "task",
        3,
        Proof::ExpireLease(ExpireLease {
            generation: 1,
            expires_at: 110,
        }),
    );
    assert_eq!(timer.send(&stale).await?.refusal, "stale or early expiry");
    let handoff = ReleaseTask {
        generation: 1,
        reason: "handoff".into(),
        note: "inspect the truncated trace".into(),
    };
    let release = command("release", "task", 3, Proof::ReleaseTask(handoff.clone()));
    let renewed = rig.bind_as::<110>("renewed", "worker", "contributor").await?;
    let released = renewed.send(&release).await?;
    assert_eq!(released.event, "TaskReleased");
    let replacement = rig.bind::<110>("replacement", "contributor").await?;
    assert_eq!(replacement.send(&take("replace", 4)).await?.event, "TaskLeased");
    let late = rig.bind_as::<120>("late", "replacement", "contributor").await?;
    let artifact: ObjectPin = rig.store.stage("proofs", b"late model").await?.into();
    assert_eq!(
        late.send(&submit("late", 5, 2, &artifact)).await?.refusal,
        "lease expired or held by another attempt"
    );
    let service = rig.reopen::<120>().await?;
    assert_eq!(events(&service.process("proofs", 2).await?), ["TaskLeaseExpired"]);
    rig.restart_writers().await?;
    let records = rig.store.read("proofs").await?;
    let record = records
        .iter()
        .find(|r| r.sequence == released.sequence)
        .context("missing release")?;
    let Some(decision::Outcome::Accepted(fact)) = Decision::decode(record.bytes.as_slice())?.outcome else {
        bail!("expected committed release")
    };
    let Some(fact::Value::Proof(proof)) = fact.value else {
        bail!("missing proof fact")
    };
    assert_eq!(proof.fact, Some(proof_event::Fact::TaskReleased(handoff)));
    let state = rig.reopen::<130>().await?.load("proofs").await?;
    assert!(state.pins.is_empty());
    assert_eq!(state.version("task", "task"), 6);
    let view = serde_json::to_value(state.proofs.view(130, &state.restrictions(), &state.policy))?;
    assert_eq!(view["tasks"]["task"]["remaining_attempts"], 0);
    assert_eq!(view["tasks"]["task"]["available"], false);
    Ok(())
}

#[tokio::test]
async fn a_dispatched_check_expires_and_only_the_replacement_can_return_bad_work() -> Result<()> {
    let (mut rig, grants, artifact) = submitted(requirement("task", 7, false)).await?;
    let service = rig.reopen::<100>().await?;
    assert_eq!(
        grants.send(&check("self", 3, 1, "worker", 120)).await?.refusal,
        "verifier is not independent"
    );
    assert_eq!(
        grants.send(&check("first", 3, 1, "v1", 120)).await?.event,
        "CheckAuthorized"
    );
    assert_eq!(events(&service.process("proofs", 2).await?), ["CheckRequested"]);
    let evidence: ObjectPin = rig.store.stage("proofs", b"unaccepted support").await?.into();
    let self_check = rig.bind_as::<110>("self", "worker", "verifier").await?;
    assert_eq!(
        self_check
            .send(&attest("self-report", "first", &artifact, &evidence))
            .await?
            .refusal,
        "terminal check or wrong verifier"
    );
    let first = rig.bind::<120>("v1", "verifier").await?;
    assert_eq!(
        first
            .send(&attest("expired", "first", &artifact, &evidence))
            .await?
            .refusal,
        "expired, stale or withdrawn check grant"
    );
    let resumed = rig.reopen::<120>().await?;
    assert_eq!(events(&resumed.process("proofs", 2).await?), ["CheckInterrupted"]);
    let coordinator = rig.bind_as::<120>("next", "grants", "coordinator").await?;
    assert_eq!(
        coordinator.send(&check("second", 4, 2, "v2", 150)).await?.event,
        "CheckAuthorized"
    );
    assert_eq!(events(&resumed.process("proofs", 2).await?), ["CheckRequested"]);
    assert_eq!(
        first
            .send(&attest("wrong", "second", &artifact, &evidence))
            .await?
            .refusal,
        "terminal check or wrong verifier"
    );
    let second = rig.bind::<120>("v2", "verifier").await?;
    for field in ["inventory", "controls"] {
        let mut empty = attest(field, "second", &artifact, &evidence);
        let Some(Action::Proof(ProofCommand {
            action: Some(Proof::RecordSupport(report)),
            ..
        })) = &mut empty.action
        else {
            bail!("expected a support command")
        };
        if field == "inventory" {
            report.inventory.clear();
        } else {
            report.controls.clear();
        }
        assert_eq!(
            second.send(&empty).await?.refusal,
            "scope, inventory or controls mismatch"
        );
    }
    assert!(resumed.process("proofs", 1).await?.is_empty());
    let reason = ProofReason {
        reason: "incomplete trace".into(),
    };
    let reject = command("reject", "second", 1, Proof::RejectSubmission(reason.clone()));
    assert_eq!(second.send(&reject).await?.event, "SubmissionRejected");
    let return_task = command("return", "task", 5, Proof::ReturnTask(reason));
    assert_eq!(coordinator.send(&return_task).await?.event, "TaskReturned");
    rig.restart_writers().await?;
    let state = rig.reopen::<125>().await?.load("proofs").await?;
    let view = serde_json::to_value(state.proofs.view(125, &state.restrictions(), &state.policy))?;
    assert_eq!(view["checks"]["first"]["status"], "interrupted");
    assert_eq!(view["checks"]["second"]["status"], "rejected");
    assert_eq!(view["tasks"]["task"]["available"], true);
    assert_eq!(state.pins.len(), 1);
    assert_eq!(state.pins.get(&artifact.generation), Some(&artifact));
    let replacement = rig.bind::<125>("replacement", "contributor").await?;
    assert_eq!(replacement.send(&take("retake", 6)).await?.event, "TaskLeased");
    let corrected: ObjectPin = rig.store.stage("proofs", b"corrected model").await?.into();
    assert_eq!(
        replacement.send(&submit("corrected", 7, 2, &corrected)).await?.event,
        "WorkSubmitted"
    );
    let new_grants = rig.bind::<125>("renewed", "coordinator").await?;
    assert_eq!(
        new_grants
            .send(&check("old-worker", 8, 1, "worker", 160))
            .await?
            .refusal,
        "verifier is not independent"
    );
    assert_eq!(
        new_grants.send(&check("corrected-check", 8, 1, "v3", 160)).await?.event,
        "CheckAuthorized"
    );
    let fresh = rig.reopen::<125>().await?;
    assert_eq!(events(&fresh.process("proofs", 2).await?), ["CheckRequested"]);
    let verifier = rig.bind::<125>("v3", "verifier").await?;
    assert_eq!(
        verifier
            .send(&attest("old-model", "corrected-check", &artifact, &evidence))
            .await?
            .refusal,
        "untrusted, duplicate or mismatched receipt"
    );
    let report: ObjectPin = rig.store.stage("proofs", b"corrected result").await?.into();
    assert_eq!(
        verifier
            .send(&attest("corrected-report", "corrected-check", &corrected, &report))
            .await?
            .event,
        "ClaimSupportVerified"
    );
    assert_eq!(events(&fresh.process("proofs", 2).await?), ["TaskConcluded"]);
    let state = fresh.load("proofs").await?;
    assert_eq!(state.pins.len(), 3);
    assert!(!state.pins.contains_key(&evidence.generation));
    assert_eq!(state.proofs.evidence("rule"), [report.digest].into());
    Ok(())
}

#[tokio::test]
async fn contradictory_independent_verdicts_block_conclusion_and_review_after_restart() -> Result<()> {
    let mut request = requirement("task", 7, false);
    request.slots.push("second".into());
    let (mut rig, grants, artifact) = submitted(request).await?;
    assert_eq!(
        grants.send(&check("a", 3, 1, "alice", 130)).await?.event,
        "CheckAuthorized"
    );
    let repeated = check_slot("repeat", 4, 1, "alice", 130, "second");
    assert_eq!(grants.send(&repeated).await?.refusal, "verifier is not independent");
    let other = check_slot("b", 4, 1, "bob", 130, "second");
    assert_eq!(grants.send(&other).await?.event, "CheckAuthorized");
    let service = rig.reopen::<100>().await?;
    assert_eq!(
        events(&service.process("proofs", 4).await?),
        ["CheckRequested", "CheckRequested"]
    );

    let alice = rig.bind::<101>("alice", "verifier").await?;
    let bob = rig.bind::<101>("bob", "verifier").await?;
    let support: ObjectPin = rig.store.stage("proofs", b"verification receipt").await?.into();
    let adverse: ObjectPin = rig.store.stage("proofs", b"refutation receipt").await?.into();
    let trace: ObjectPin = rig.store.stage("proofs", b"counterexample trace").await?.into();
    let approve = attest("support", "a", &artifact, &support);
    let mut refute = command(
        "refute",
        "b",
        1,
        Proof::RecordRefutation(RecordRefutation {
            receipt: adverse.digest.clone(),
            artifact: artifact.digest,
            manifest: "source".into(),
            witness: trace.digest.clone(),
            clause: "invariant".into(),
        }),
    );
    refute.pins = vec![adverse, trace];
    let (yes, no) = tokio::try_join!(alice.send(&approve), bob.send(&refute))?;
    assert_eq!(yes.event, "ClaimSupportVerified");
    assert_eq!(no.event, "CounterexampleVerified");
    rig.restart_writers().await?;
    let restored = rig.reopen::<140>().await?;
    assert!(restored.process("proofs", 8).await?.is_empty());
    let coordinator = rig.bind::<140>("coordinator", "coordinator").await?;
    let conclude = command("conclude", "task", 5, Proof::ConcludeTask(ConcludeTask {}));
    assert_eq!(
        coordinator.send(&conclude).await?.refusal,
        "contradictory check outcomes"
    );
    let reviewer = rig.bind::<140>("reviewer", "reviewer").await?;
    let accept = command(
        "accept",
        "rule",
        3,
        Proof::AcceptClaim(AcceptClaim {
            decision: "decision".into(),
            receipts: vec![support.digest],
            route: String::new(),
        }),
    );
    assert_eq!(reviewer.send(&accept).await?.refusal, "pending or adverse direct check");
    let state = restored.load("proofs").await?;
    assert_eq!(state.version("task", "task"), 5);
    assert_eq!(state.version("claim", "rule"), 3);
    assert_eq!(state.pins.len(), 4);
    assert!(state.proofs.evidence("rule").is_empty());
    assert!(!state.published("rule", "source"));
    let view = serde_json::to_value(state.proofs.view(140, &state.restrictions(), &state.policy))?;
    assert_eq!(view["checks"]["a"]["status"], "supported");
    assert_eq!(view["checks"]["b"]["status"], "refuted");
    assert_eq!(view["tasks"]["task"]["status"], "submitted");
    Ok(())
}
