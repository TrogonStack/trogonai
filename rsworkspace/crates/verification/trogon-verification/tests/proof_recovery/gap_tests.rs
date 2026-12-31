use super::*;
use anyhow::Context;
use prost::Message;
use trogon_verification::{Principal, Service, jetstream::JetStreamJournal, owner};

fn obligation(task: &str, method: &str, inventory: &str, allocation: u64) -> ProofRequirement {
    ProofRequirement {
        method: method.into(),
        inventory: vec![inventory.into()],
        ..requirement(task, allocation, false)
    }
}

async fn record(service: &Service<JetStreamJournal>, cmd: &Command, event: &str) -> Result<()> {
    let (_, role) = owner(cmd.action.as_ref().context("missing action")?)?;
    let receipt = service
        .submit(
            Principal {
                project: "proofs",
                actor: role,
                role,
            },
            cmd,
        )
        .await?;
    assert_eq!(receipt.event, event, "{}: {}", cmd.id, receipt.refusal);
    Ok(())
}

async fn finish(rig: &Rig, service: &Service<JetStreamJournal>, requirement: &ProofRequirement) -> Result<String> {
    let task = &requirement.task;
    let mut lease = take(&format!("take-{task}"), 1);
    lease.key.clone_from(task);
    record(service, &lease, "TaskLeased").await?;

    let artifact: ObjectPin = rig.store.stage("proofs", task.as_bytes()).await?.into();
    let mut upload = submit(&format!("submit-{task}"), 2, 1, &artifact);
    upload.key.clone_from(task);
    record(service, &upload, "WorkSubmitted").await?;

    let check_id = format!("check-{task}");
    let mut grant = check(&check_id, 3, 1, "verifier", 150);
    grant.key.clone_from(task);
    record(service, &grant, "CheckAuthorized").await?;
    let request = command(
        &format!("request-{task}"),
        &check_id,
        0,
        Proof::RequestCheck(RequestCheck { task: task.clone() }),
    );
    record(service, &request, "CheckRequested").await?;

    let evidence: ObjectPin = rig
        .store
        .stage("proofs", requirement.inventory[0].as_bytes())
        .await?
        .into();
    let mut support = command(
        &format!("support-{task}"),
        &check_id,
        1,
        Proof::RecordSupport(RecordSupport {
            receipt: evidence.digest.clone(),
            artifact: artifact.digest,
            manifest: "source".into(),
            method: requirement.method.clone(),
            inventory: requirement.inventory.clone(),
            controls: requirement.controls.clone(),
        }),
    );
    support.pins.push(evidence.clone());
    record(service, &support, "ClaimSupportVerified").await?;
    let conclude = command(&format!("finish-{task}"), task, 4, Proof::ConcludeTask(ConcludeTask {}));
    record(service, &conclude, "TaskConcluded").await?;
    Ok(evidence.digest)
}

#[tokio::test]
async fn recovery_offers_only_the_remaining_hydro_gap_and_preserves_prior_support() -> Result<()> {
    let law = obligation("l", "lean", "removalPreventsResume", 1);
    let binding = obligation("b", "lean", "projectionBinding", 1);
    let hydro = obligation("h", "hydro", "removal_stays_terminal_across_client_interleavings", 40);
    let mut rig = Rig::start(vec![law.clone(), binding.clone(), hydro.clone()], 42).await?;
    let initial = rig.reopen::<100>().await?;
    assert_eq!(
        events(&initial.process("proofs", 2).await?),
        ["WorkAuthorized", "WorkAuthorized"]
    );
    let mut receipts = Vec::new();
    for requirement in [&law, &binding] {
        let task = &requirement.task;
        let offer = command(
            &format!("offer-{task}"),
            task,
            0,
            Proof::OfferTask(OfferTask { claim: "rule".into() }),
        );
        record(&initial, &offer, "TaskOffered").await?;
        receipts.push(finish(&rig, &initial, requirement).await?);
    }
    drop(initial);
    rig.restart_writers().await?;
    let resolver = rig.reopen::<104>().await?;
    let before = resolver.load("proofs").await?;
    let view = serde_json::to_value(before.proofs.view(104, &before.restrictions(), &before.policy))?;
    assert_eq!(view["claims"]["rule"]["remaining"], 40);
    for task in ["l", "b"] {
        assert_eq!(view["tasks"][task]["status"], "supported");
    }
    assert_eq!(events(&resolver.process("proofs", 1).await?), ["WorkAuthorized"]);
    let prefix = rig.store.read("proofs").await?;
    let grant = Decision::decode(prefix.last().context("missing authorization")?.bytes.as_slice())?;
    assert_eq!(
        grant.work,
        [Work {
            operation: "h".into(),
            destination: "offer-task".into(),
            payload: "rule".into()
        }]
    );
    drop(resolver);

    rig.restart_writers().await?;
    let left = rig.reopen::<105>().await?;
    let right = rig.reopen::<105>().await?;
    assert_eq!(left.load("proofs").await?.version("task", "h"), 0);
    assert_eq!(rig.store.read("proofs").await?, prefix);
    let (one, two) = tokio::try_join!(left.process("proofs", 4), right.process("proofs", 4))?;
    assert!(!one.is_empty() || !two.is_empty());
    assert!(one.iter().chain(&two).all(|receipt| receipt.event == "TaskOffered"));
    let offered = left.load("proofs").await?;
    assert_eq!(offered.position, before.position + 2);
    assert_eq!(offered.version("task", "h"), 1);
    assert_eq!(offered.version("claim", "rule"), 5);
    let view = serde_json::to_value(offered.proofs.view(105, &offered.restrictions(), &offered.policy))?;
    assert_eq!(view["claims"]["rule"]["remaining"], 0);
    assert!(right.process("proofs", 4).await?.is_empty());

    let hydro_receipt = finish(&rig, &left, &hydro).await?;
    let accept = |id, receipts| {
        command(
            id,
            "rule",
            5,
            Proof::AcceptClaim(AcceptClaim {
                decision: "decision".into(),
                route: String::new(),
                receipts,
            }),
        )
    };
    let reviewer = rig.bind::<105>("reviewer", "reviewer").await?;
    let incomplete = accept("hydro-only", vec![hydro_receipt.clone()]);
    assert_eq!(
        reviewer.send(&incomplete).await?.refusal,
        "decision packet differs from verified references"
    );
    receipts.push(hydro_receipt);
    assert_eq!(
        reviewer.send(&accept("complete", receipts.clone())).await?.event,
        "ClaimAccepted"
    );
    assert_eq!(
        right.load("proofs").await?.proofs.evidence("rule"),
        receipts.into_iter().collect()
    );
    Ok(())
}
