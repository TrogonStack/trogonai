#[path = "proof_recovery/gap_tests.rs"]
mod gap_tests;
#[path = "proof_recovery/submissions_tests.rs"]
mod submissions_tests;
#[path = "proof_recovery/support.rs"]
mod support;

use anyhow::Result;
use support::*;
use trogon_verification::{
    Journal,
    wire::{command::Action, proof_command::Action as Proof, *},
};

#[tokio::test]
async fn restarting_after_authorization_times_out_the_missing_dispatch_without_reuploading() -> Result<()> {
    const RESUME: u64 = 160;
    let mut rig = Rig::start(vec![requirement("task", 7, false)], 7).await?;
    let provider = rig.bind::<100>("worker", "contributor").await?;
    let coordinator = rig.bind::<100>("grants", "coordinator").await?;
    let before = rig.reopen::<100>().await?;
    assert_eq!(
        events(&before.process("proofs", 4).await?),
        ["WorkAuthorized", "TaskOffered"]
    );
    assert_eq!(provider.send(&take("take", 1)).await?.event, "TaskLeased");
    let artifact: ObjectPin = rig.store.stage("proofs", b"submitted model").await?.into();
    assert_eq!(
        provider.send(&submit("submit", 2, 1, &artifact)).await?.event,
        "WorkSubmitted"
    );
    let first = check("first", 3, 1, "checker", 120);
    assert_eq!(coordinator.send(&first).await?.event, "CheckAuthorized");
    for (id, timed_out) in [("early", true), ("never-started", false)] {
        let report = command(
            id,
            "first",
            0,
            Proof::ReportInterruption(ReportInterruption {
                diagnostic: "worker unavailable".into(),
                timed_out,
            }),
        );
        assert!(!coordinator.send(&report).await?.refusal.is_empty());
    }
    let authorized = before.load("proofs").await?;
    assert_eq!(authorized.version("check", "first"), 0);
    let pending = |now| {
        let mut work = authorized
            .proofs
            .pending(now, &authorized.restrictions(), &authorized.policy);
        assert_eq!(work.len(), 1);
        let item = work.remove(0);
        assert_eq!(item.key, "first");
        item.command.action
    };
    assert!(matches!(pending(119), Some(Proof::RequestCheck(request)) if request.task == "task"));
    for now in [120, RESUME] {
        assert!(matches!(pending(now), Some(Proof::ReportInterruption(report)) if report.timed_out));
    }
    drop(before);
    let restored = rig.reopen::<RESUME>().await?;
    let other = rig.reopen::<RESUME>().await?;
    let (a, b) = tokio::try_join!(restored.process("proofs", 4), other.process("proofs", 4))?;
    assert!(!a.is_empty() || !b.is_empty());
    assert!(a.iter().chain(&b).all(|receipt| receipt.event == "CheckInterrupted"));
    let interrupted = restored.load("proofs").await?;
    assert_eq!(interrupted.version("check", "first"), 1);
    assert_eq!(interrupted.version("task", "task"), 4);
    assert_eq!(interrupted.pins.len(), 1);
    assert_eq!(interrupted.pins.get(&artifact.generation), Some(&artifact));
    let retry = rig.bind::<RESUME>("retry", "coordinator").await?;
    for invalid in [
        check("repeated", 4, 1, "checker", 170),
        check("over-limit", 4, 3, "checker", 170),
        check("self-check", 4, 2, "worker", 170),
        check("expired", 4, 2, "checker", RESUME),
    ] {
        assert!(!retry.send(&invalid).await?.refusal.is_empty());
    }
    let second = check("second", 4, 2, "checker", 170);
    let accepted = retry.send(&second).await?;
    assert_eq!(accepted.event, "CheckAuthorized");
    assert_eq!(events(&other.process("proofs", 4).await?), ["CheckRequested"]);
    let authorizer = rig.bind::<RESUME>("checker", "verifier").await?;
    let evidence: ObjectPin = rig.store.stage("proofs", b"checked model").await?.into();
    let support = attest("verify", "second", &artifact, &evidence);
    let mut late = support.clone();
    late.id = "late".into();
    late.key = "first".into();
    assert!(!authorizer.send(&late).await?.refusal.is_empty());
    let result = authorizer.send(&support).await?;
    assert_eq!(result.event, "ClaimSupportVerified");
    assert_eq!(events(&restored.process("proofs", 4).await?), ["TaskConcluded"]);
    let prefix = rig.store.read("proofs").await?;
    assert_eq!(retry.send(&second).await?, accepted);
    assert_eq!(authorizer.send(&support).await?, result);
    assert!(rig.reopen::<175>().await?.process("proofs", 4).await?.is_empty());
    assert_eq!(prefix, rig.store.read("proofs").await?);
    let state = other.load("proofs").await?;
    assert_eq!(state.pins.len(), 2);
    assert_eq!(state.version("claim", "rule"), 3);
    assert_eq!(state.receipts.iter().filter(|r| r.event == "WorkSubmitted").count(), 1);
    Ok(())
}

#[tokio::test]
async fn competing_contributor_grants_recover_their_own_receipts_without_reviving_an_old_lease() -> Result<()> {
    let mut rig = Rig::start(vec![requirement("task", 7, false)], 7).await?;
    let one = rig.bind::<100>("one", "contributor").await?;
    let two = rig.bind::<100>("two", "contributor").await?;
    let initial = rig.reopen::<100>().await?;
    assert_eq!(
        events(&initial.process("proofs", 2).await?),
        ["WorkAuthorized", "TaskOffered"]
    );
    let left = take("take-one", 1);
    let right = take("take-two", 1);
    let (a, b) = tokio::try_join!(one.send(&left), two.send(&right))?;
    let (winning, old, winner, denied) = if a.event == "TaskLeased" {
        (&one, &left, &a, &b)
    } else {
        (&two, &right, &b, &a)
    };
    assert_eq!(winner.event, "TaskLeased");
    assert_eq!(denied.refusal, "version conflict");
    assert!(one.send(&right).await.is_err());
    assert!(two.send(&left).await.is_err());
    let prefix = rig.store.read("proofs").await?;
    let later = rig.reopen::<110>().await?;
    let recovered = later.load("proofs").await?;
    assert_eq!(recovered.version("task", "task"), 2);
    assert_eq!(prefix, rig.store.read("proofs").await?);
    assert_eq!(events(&later.process("proofs", 1).await?), ["TaskLeaseExpired"]);
    let replacement = rig.bind::<110>("replacement", "contributor").await?;
    let acquired = replacement.send(&take("replacement", 3)).await?;
    assert_eq!(acquired.event, "TaskLeased");
    assert_eq!(a, one.send(&left).await?);
    assert_eq!(b, two.send(&right).await?);
    assert_eq!(winner, &winning.send(old).await?);
    let artifact: ObjectPin = rig.store.stage("proofs", b"worker output").await?.into();
    let stale = submit("stale", 4, 2, &artifact);
    let old_refusal = winning.send(&stale).await?;
    assert_eq!(old_refusal.refusal, "lease expired or held by another attempt");
    assert!(
        !replacement
            .send(&submit("old-generation", 4, 1, &artifact))
            .await?
            .refusal
            .is_empty()
    );
    let mut missing = submit("missing-pin", 4, 2, &artifact);
    missing.pins.clear();
    assert_eq!(
        replacement.send(&missing).await?.refusal,
        "missing verified object for artifact or receipt"
    );
    assert!(later.load("proofs").await?.pins.is_empty());
    let current = submit("valid", 4, 2, &artifact);
    let accepted = replacement.send(&current).await?;
    assert_eq!(accepted.event, "WorkSubmitted");
    let prefix = rig.store.read("proofs").await?;
    assert_eq!(old_refusal, winning.send(&stale).await?);
    assert_eq!(accepted, replacement.send(&current).await?);
    let state = rig.reopen::<121>().await?.load("proofs").await?;
    assert_eq!(state.version("task", "task"), 5);
    assert_eq!(state.pins.len(), 1);
    assert_eq!(prefix, rig.store.read("proofs").await?);
    Ok(())
}

#[tokio::test]
async fn competing_reservations_and_a_deferred_question_share_one_replayed_allowance() -> Result<()> {
    let requirements = vec![
        requirement("alpha", 6, false),
        requirement("beta", 6, false),
        requirement("clarify", 4, true),
    ];
    let mut rig = Rig::start(requirements, 10).await?;
    let first = rig.bind::<100>("first", "resolver").await?;
    let second = rig.bind::<100>("second", "resolver").await?;
    let reserve = |id: &str, version, obligation: &str| {
        command(
            id,
            "rule",
            version,
            Proof::AuthorizeWork(AuthorizeWork {
                obligation: obligation.into(),
            }),
        )
    };
    let alpha = reserve("reserve-alpha", 2, "alpha");
    let beta = reserve("reserve-beta", 2, "beta");
    let (a, b) = tokio::try_join!(first.send(&alpha), second.send(&beta))?;
    let (funded, unfunded) = if a.event == "WorkAuthorized" {
        assert_eq!(b.refusal, "version conflict");
        ("alpha", "beta")
    } else {
        assert_eq!(a.refusal, "version conflict");
        assert_eq!(b.event, "WorkAuthorized");
        ("beta", "alpha")
    };
    let replay = rig.reopen::<101>().await?;
    let reserved = replay.load("proofs").await?;
    assert_eq!(reserved.version("task", funded), 0);
    assert_eq!(reserved.version("claim", "rule"), 3);
    assert_eq!(
        first.send(&reserve("over", 3, unfunded)).await?.refusal,
        "insufficient budget or duplicate grant"
    );
    assert_eq!(
        second.send(&reserve("held", 3, "clarify")).await?.refusal,
        "held or expired obligation"
    );
    assert_eq!(events(&replay.process("proofs", 1).await?), ["PolicyQuestionRaised"]);
    let fresh = rig.reopen::<102>().await?;
    assert_eq!(events(&fresh.process("proofs", 8).await?), ["TaskOffered"]);
    let offered = fresh.load("proofs").await?;
    assert_eq!(offered.version("task", funded), 1);
    assert_eq!(offered.version("task", "clarify"), 0);
    let expert = rig.bind::<102>("domain", "domain-expert").await?;
    let answer = command(
        "answer",
        "rule",
        4,
        Proof::RecordPolicyDecision(RecordPolicyDecision {
            question: "clarify".into(),
            interpretation: "refuse after removal".into(),
            rationale: "confirmed scope".into(),
            requires_revision: false,
        }),
    );
    assert!(first.send(&answer).await.is_err());
    let answered = expert.send(&answer).await?;
    assert_eq!(answered.event, "PolicyQuestionAnswered");
    assert_eq!(events(&fresh.process("proofs", 1).await?), ["WorkAuthorized"]);
    let final_scan = rig.reopen::<103>().await?;
    assert_eq!(events(&final_scan.process("proofs", 8).await?), ["TaskOffered"]);
    let prefix = rig.store.read("proofs").await?;
    assert_eq!(a, first.send(&alpha).await?);
    assert_eq!(b, second.send(&beta).await?);
    assert_eq!(answered, expert.send(&answer).await?);
    assert!(final_scan.process("proofs", 8).await?.is_empty());
    assert_eq!(prefix, rig.store.read("proofs").await?);
    let state = final_scan.load("proofs").await?;
    let view = serde_json::to_value(state.proofs.view(103, &state.restrictions(), &state.policy))?;
    assert_eq!(view["claims"]["rule"]["remaining"], 0);
    assert_eq!(view["claims"]["rule"]["questions"], serde_json::json!({}));
    assert_eq!(view["tasks"][funded]["available"], true);
    assert_eq!(view["tasks"]["clarify"]["available"], true);
    assert_eq!(state.version("task", unfunded), 0);
    assert_eq!(state.version("claim", "rule"), 6);
    Ok(())
}
