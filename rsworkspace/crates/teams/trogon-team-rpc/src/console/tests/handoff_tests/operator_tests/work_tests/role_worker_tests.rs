use super::super::super::{agent, broker::ReviewerGrants, receive};
use super::*;
use anyhow::{Context as _, ensure};
use futures::StreamExt;
use std::time::Duration;
use tokio::time::timeout;
use trogonai_proto::peers::v1alpha1 as peer;

use super::claimed_fixture::PRIVATE;

mod recovery_tests;

fn generic_offer() -> OfferWorkRequest {
    OfferWorkRequest {
        task_id: Some("generic-1".into()),
        offer_id: Some("generic-offer".into()),
        correlation_id: Some("unrelated-review".into()),
        evidence_ref: Some("generic-input".into()),
        ..offer()
    }
}

fn role_args() -> Vec<String> {
    vec![
        "run-role".into(),
        "--project".into(),
        setup::project().value,
        "--team".into(),
        "checkout".into(),
        "--role".into(),
        "reviewer".into(),
        "--max-budget".into(),
        "3".into(),
        "--wait-seconds".into(),
        "15".into(),
        "--acp-prefix".into(),
        "checkout_reviewer".into(),
    ]
}

fn without_private(body: &[u8]) {
    assert!(!String::from_utf8_lossy(body).contains(PRIVATE));
}

async fn silent(command: tokio::process::Command) -> Result<()> {
    let output = run_command(command, None).await?;
    ensure!(output.status.success(), "run-role failed: {}", output.status);
    ensure!(
        String::from_utf8(output.stdout)?.trim_end().is_empty(),
        "run-role emitted private output"
    );
    Ok(())
}

fn get(task_id: Option<String>) -> GetWorkRequest {
    GetWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id,
    }
}

#[tokio::test]
async fn packaged_run_role_skips_generic_offer_and_completes_one_private_assignment() -> Result<()> {
    verify_packaged_worker(Assignment::Manual).await
}

#[tokio::test]
async fn packaged_worker_uses_standing_authority_without_a_human_offer() -> Result<()> {
    verify_packaged_worker(Assignment::Automatic).await
}

#[tokio::test]
async fn packaged_worker_completes_a_queued_request_after_sender_reconnect() -> Result<()> {
    verify_packaged_worker(Assignment::Queued).await
}

enum Assignment {
    Manual,
    Automatic,
    Queued,
}

async fn verify_packaged_worker(assignment: Assignment) -> Result<()> {
    let automatic = !matches!(assignment, Assignment::Manual);
    let queued = matches!(assignment, Assignment::Queued);
    let Some((broker, responder)) = Broker::packaged_review_grants(ReviewerGrants::PrivateRole).await? else {
        return Ok(());
    };
    let Some(_) = broker.peer_process("remy")? else {
        // Cargo unit tests do not receive the packaged binary. Bazel supplies it.
        return Ok(());
    };
    let service = broker.service().await?;
    let setup = Setup::with_callers(
        jetstream::new(service.clone()),
        &[("quinn", "quinn"), ("remy", "review-agent")],
    )
    .await?;
    let host = setup.work_host_options(false, automatic).await?;
    if automatic {
        super::automatic_offer_tests::allow_review(&setup, "review-agent").await?;
    }
    let peers = host.register(&service).await?;
    let work = host.register_work(&service).await?;
    let mut scans = service
        .subscribe("peer.v1.remy.TeamWorkService.ListEligibleWork")
        .await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    setup.grant("review-agent").await?;

    let generic = generic_offer();
    let posted_generic = send(&app, &operator, WORK, "OfferWork", &generic, StatusCode::OK).await?;
    without_private(&posted_generic);
    assert_eq!(
        send(&app, &operator, WORK, "OfferWork", &generic, StatusCode::OK).await?,
        posted_generic
    );

    remy.detach(&peer::DetachRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
    })
    .await?;

    if queued {
        // Neither Session is attached when the worker starts. The packaged
        // sender resumes this exact request after the reviewer advertises.
        let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
        let request = super::deferred_role_tests::deferred_role_send(&lead, "role-worker-1", 60);
        let pending = quinn.send(&request).await?;
        assert!(pending.queued_until_ms.is_some());
        assert!(!pending.message.is_set());
        quinn
            .detach(&peer::DetachRequest {
                attachment_ref: lead.attachment.attachment_ref.clone(),
            })
            .await?;
        let mut sender = broker
            .peer_process("quinn")?
            .ok_or_else(|| anyhow::anyhow!("missing sender"))?;
        sender.args(["status", "--request-id", "role-worker-1"]);
        let receipt = super::super::packaged_tests::invoke(sender, None).await?;
        without_private(receipt.as_bytes());
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&receipt)?,
            serde_json::json!({"status":"queued", "queued_until_ms": pending.queued_until_ms})
        );
    }

    let mut process = broker
        .peer_process("remy")?
        .ok_or_else(|| anyhow::anyhow!("missing packaged team-peer"))?;
    process.args(role_args());
    acp_nats::jetstream::provision::provision_streams(
        &acp_nats::NatsJetStreamClient::new(setup.js.clone()),
        &acp_nats::AcpPrefix::new("checkout_reviewer")?,
    )
    .await?;

    let assignment_flow = async {
        let worker = silent(process);
        let publish = async {
            // Wait until the idle role worker has scanned while only the
            // unrelated generic offer is eligible, then prove it was skipped
            // before the private assignment and signed correlated offer arrive.
            for _ in 0..2 {
                tokio::time::timeout(Duration::from_secs(5), scans.next())
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("missing discovery request"))?;
            }
            let idle = operator.activity(&setup, &host).await?;
            assert!(idle.agents.iter().any(|agent| {
                agent.agent_id.as_deref() == Some("review-agent")
                    && agent.availability.as_deref() == Some("ready")
                    && agent.delivery_capability.as_deref() == Some("private_role_worker")
                    && agent.private_role_id.as_deref() == Some("reviewer")
                    && agent.private_max_budget == Some(3)
            }));
            let remy_id = trogon_peer::PeerId::parse(
                reviewer
                    .peer_id
                    .as_deref()
                    .ok_or_else(|| anyhow::anyhow!("missing remy peer id"))?,
            )?;
            let store = setup.peer_store().await?;
            let idle_history = store.history(&remy_id).await?;
            assert_eq!(idle_history.state().private_role_id.as_deref(), Some("reviewer"));
            assert_eq!(idle_history.state().private_max_budget, Some(3));
            drop(store);
            let generic_body = send(
                &app,
                &operator,
                WORK,
                "GetWork",
                &get(generic.task_id.clone()),
                StatusCode::OK,
            )
            .await?;
            without_private(&generic_body);
            let skipped = GetWorkResponse::decode_from_slice(&generic_body)?;
            assert_eq!(skipped.work.status.as_deref(), Some("offered"));
            assert_eq!(skipped.work.task_id, generic.task_id);
            assert!(skipped.work.holder_id.is_none());

            let send_by_role = async || -> Result<String> {
                let mut sender = broker
                    .peer_process("quinn")?
                    .ok_or_else(|| anyhow::anyhow!("missing sender"))?;
                sender.args([
                    "send",
                    "--role",
                    "reviewer",
                    "--budget",
                    "3",
                    "--require-capability",
                    "verify",
                    "--request-id",
                    "role-worker-1",
                ]);
                if queued {
                    sender.args(["--queue-for-seconds", "60"]);
                }
                super::super::packaged_tests::invoke(sender, Some(PRIVATE)).await
            };
            let request_id = send_by_role().await.context("first packaged role send")?;
            assert!(!request_id.is_empty());
            assert_eq!(send_by_role().await.context("retry packaged role send")?, request_id);

            if automatic {
                return Ok(request_id);
            }
            let correlated = OfferPrivateWorkRequest {
                offer: OfferWorkRequest {
                    correlation_id: Some(request_id.clone()),
                    ..offer()
                }
                .into(),
                recipient_agent_id: Some("review-agent".into()),
            };
            let offered = send(&app, &operator, WORK, "OfferPrivateWork", &correlated, StatusCode::OK).await?;
            without_private(&offered);
            assert_eq!(
                send(&app, &operator, WORK, "OfferPrivateWork", &correlated, StatusCode::OK).await?,
                offered
            );
            Ok::<_, anyhow::Error>(request_id)
        };
        let ((), request_id) = tokio::try_join!(worker, publish)?;
        Ok::<_, anyhow::Error>(request_id)
    };
    let review = agent::with_review_server(responder, PRIVATE, assignment_flow);
    let (reply, request_id) = tokio::select! {
        _=host.run()=>anyhow::bail!("host stopped"),
        result=timeout(Duration::from_secs(115),review)=>result??,
    };
    ensure!(!reply.trim().is_empty(), "missing managed reply text");

    let body = send(
        &app,
        &operator,
        WORK,
        "GetWork",
        &get(if automatic {
            Some(crate::handoff::automatic_task_id(&request_id))
        } else {
            offer().task_id
        }),
        StatusCode::OK,
    )
    .await?;
    without_private(&body);
    assert!(!body.windows(reply.len()).any(|part| part == reply.as_bytes()));
    let read = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(read.work.status.as_deref(), Some("completed"));
    if automatic {
        let actors = setup
            .task_actors(&crate::handoff::automatic_task_id(&request_id))
            .await?;
        assert_eq!(actors.first(), Some(&("service".into(), "team-private-offers".into())));
        assert_eq!(actors.iter().filter(|(kind, _)| kind == "service").count(), 1);
        assert!(
            actors
                .iter()
                .skip(1)
                .all(|(kind, id)| kind == "agent" && id == "review-agent")
        );
    }
    assert!(read.work.acting_agent_id.is_none());
    assert_eq!(read.work.holder_id.as_deref(), Some("review-agent"));
    assert_eq!(read.work.fencing_token, Some(1));
    assert_eq!(read.work.result_correlation_id.as_deref(), Some(request_id.as_str()));
    let reply_id = read
        .work
        .result_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing result id"))?;
    assert_eq!(read.work.result_evidence_ref.as_deref(), Some(reply_id));
    assert_ne!(reply_id, request_id);

    let generic_body = send(
        &app,
        &operator,
        WORK,
        "GetWork",
        &get(generic.task_id.clone()),
        StatusCode::OK,
    )
    .await?;
    without_private(&generic_body);
    let still_open = GetWorkResponse::decode_from_slice(&generic_body)?;
    assert_eq!(still_open.work.status.as_deref(), Some("offered"));
    assert_eq!(still_open.work.task_id, generic.task_id);
    assert!(still_open.work.holder_id.is_none());

    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let replies = tokio::select! {
        _=host.run()=>anyhow::bail!("host stopped"),
        result=receive(&quinn,&lead)=>result?,
    };
    assert_eq!(replies.messages.len(), 1);
    assert_eq!(
        replies.messages[0].metadata.reply_to_message_id.as_deref(),
        Some(request_id.as_str())
    );
    assert_eq!(replies.messages[0].metadata.message_id.as_deref(), Some(reply_id));
    ensure!(
        replies.messages[0].text.as_deref() == Some(reply.as_str()),
        "private reply mismatch"
    );
    ensure!(
        receive(&quinn, &lead).await? == replies,
        "different private batch on retry"
    );
    quinn
        .acknowledge_batch(&peer::AcknowledgeBatchRequest {
            attachment_ref: lead.attachment.attachment_ref.clone(),
            batch_id: replies.batch.batch_id.clone(),
        })
        .await?;

    let activity = operator.activity(&setup, &host).await?;
    assert!(activity.agents.iter().any(|agent| {
        agent.agent_id.as_deref() == Some("review-agent")
            && agent.availability.as_deref() == Some("offline")
            && agent.delivery_capability.is_none()
            && agent.private_role_id.is_none()
            && agent.private_max_budget.is_none()
    }));
    let remy_id = trogon_peer::PeerId::parse(
        reviewer
            .peer_id
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("missing remy peer id"))?,
    )?;
    let store = setup.peer_store().await?;
    let detached = store.history(&remy_id).await?;
    assert!(detached.state().private_role_id.is_none());
    assert!(detached.state().private_max_budget.is_none());
    drop(store);
    let wire = activity.encode_to_vec();
    without_private(&wire);
    assert!(!wire.windows(reply.len()).any(|part| part == reply.as_bytes()));
    let expected_task = automatic.then(|| crate::handoff::automatic_task_id(&request_id));
    // A completed standalone role assignment is not a three-Agent review.
    let missing = send(
        &app,
        &operator,
        crate::console::constants::REVIEW_CYCLE,
        "",
        &GetReviewCycleRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            review_handoff_id: Some(request_id.clone()),
        },
        StatusCode::NOT_FOUND,
    )
    .await?;
    without_private(&missing);
    assert!(!String::from_utf8_lossy(&missing).contains(reply_id));
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(request_id.as_str())
            && entry.automatic_task_id == expected_task
            && entry.sender_agent_id.as_deref() == Some("quinn")
            && entry.recipient_agent_id.as_deref() == Some("review-agent")
            && entry.status.as_deref() == Some("acknowledged")
    }));
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|entry| {
                !entry.requested_work.is_set()
                    && entry.automatic_task_id.is_none()
                    && entry.reply_to.as_deref() == Some(request_id.as_str())
                    && entry.sender_agent_id.as_deref() == Some("review-agent")
                    && entry.recipient_agent_id.as_deref() == Some("quinn")
                    && entry.status.as_deref() == Some("acknowledged")
            })
            .count(),
        1
    );

    // Reattach with no further matching request. An unrelated role offer
    // is still available. The one-shot command must not reserve it.
    let mut idle = broker
        .peer_process("remy")?
        .ok_or_else(|| anyhow::anyhow!("missing peer"))?;
    let mut args = role_args();
    let start = args
        .iter()
        .position(|arg| arg == "--wait-seconds")
        .ok_or_else(|| anyhow::anyhow!("missing wait"))?;
    args.drain(start..start + 2);
    idle.args(args);
    let idle = run_command(idle, None).await?;
    ensure!(
        idle.status.success() && idle.stdout == b"no_work\n",
        "unexpected idle outcome"
    );
    let open = send(&app, &operator, WORK, "GetWork", &get(generic.task_id), StatusCode::OK).await?;
    assert_eq!(
        GetWorkResponse::decode_from_slice(&open)?.work.status.as_deref(),
        Some("offered")
    );

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
