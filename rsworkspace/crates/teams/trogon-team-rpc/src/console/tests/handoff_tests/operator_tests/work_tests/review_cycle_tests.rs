mod trace;
use super::super::super::agent;
use super::*;
use anyhow::{Context as _, ensure};
use futures::StreamExt;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::time::timeout;

fn sage_role_args() -> Vec<String> {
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
        // Cover the multi-turn cycle under real inference; product max is 300s.
        "--wait-seconds".into(),
        agent::CYCLE_DEADLINE_SECS.to_string(),
        "--acp-prefix".into(),
        "checkout_sage".into(),
    ]
}

fn cycle_args(implementer: &str) -> Vec<String> {
    vec![
        "review-cycle".into(),
        "--implementer".into(),
        implementer.into(),
        "--role".into(),
        "reviewer".into(),
        "--budget".into(),
        "3".into(),
        "--require-capability".into(),
        "verify".into(),
        "--request-id".into(),
        "cycle-1".into(),
        "--acp-prefix".into(),
        "checkout_lead".into(),
        "--share-for-review".into(),
    ]
}

fn get(task_id: Option<String>) -> GetWorkRequest {
    GetWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id,
    }
}

fn without_private(body: &[u8], private: &str) {
    assert!(!String::from_utf8_lossy(body).contains(private));
}

async fn silent(command: tokio::process::Command) -> Result<()> {
    let output = run_command_within(command, None, agent::CYCLE_BUDGET).await?;
    ensure!(output.status.success(), "peer command failed: {}", output.status);
    ensure!(
        String::from_utf8(output.stdout)?.trim_end().is_empty(),
        "peer emitted private output"
    );
    Ok(())
}

async fn invoke_cycle(command: tokio::process::Command, input: Option<&str>) -> Result<String> {
    let output = run_command_within(command, input, agent::CYCLE_BUDGET).await?;
    ensure!(output.status.success(), "peer command failed: {}", output.status);
    Ok(String::from_utf8(output.stdout)?.trim_end().to_owned())
}

fn parse_cycle(stdout: &str) -> Result<serde_json::Value> {
    let document = serde_json::from_str::<serde_json::Value>(stdout)?;
    for field in ["implementation_id", "review_id", "revision_id", "reply_id"] {
        let id = document[field]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("missing {field}"))?;
        ensure!(!id.is_empty(), "empty {field}");
    }
    Ok(document)
}

#[tokio::test]
async fn packaged_review_cycle_routes_standing_review_and_replays_after_restart() -> Result<()> {
    let feature =
        String::from("Implement a guard against duplicate payment retries after timeout. Return a short patch.");
    let broker = Broker::with_sage().await?;
    let Some(_) = broker.peer_process("quinn")? else {
        // Cargo unit tests do not receive the packaged binary. Bazel supplies it.
        return Ok(());
    };
    let service = broker.service().await?;
    let setup = Setup::with_sage(jetstream::new(service.clone())).await?;
    let host = setup.work_host_options(false, true).await?;
    super::automatic_offer_tests::allow_review(&setup, "sage").await?;
    let peers = host.register(&service).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;
    setup.grant("sage").await?;

    let mut enroll = broker
        .peer_process("remy")?
        .ok_or_else(|| anyhow::anyhow!("missing packaged team-peer"))?;
    enroll.arg("enroll");
    let remy_id = super::super::packaged_tests::invoke(enroll, None).await?;
    ensure!(!remy_id.is_empty(), "missing Remy peer id");

    let remy_acp = agent::cycle_responder(broker.service().await?, "checkout_reviewer", "session-remy", 2).await?;
    let sage_acp = agent::cycle_responder(broker.service().await?, "checkout_sage", "session-sage", 1).await?;
    let quinn_acp = agent::cycle_responder(broker.service().await?, "checkout_lead", "session-quinn", 1).await?;

    let mut acknowledgments = service.subscribe("peer.v1.quinn.PeerService.AcknowledgeBatch").await?;
    service.flush().await?;
    let cycle = async {
        let mut remy = broker
            .peer_process("remy")?
            .ok_or_else(|| anyhow::anyhow!("missing Remy"))?;
        remy.args(["run", "--acp-prefix", "checkout_reviewer", "--max-turns", "2"]);
        let mut sage = broker
            .peer_process("sage")?
            .ok_or_else(|| anyhow::anyhow!("missing Sage"))?;
        sage.args(sage_role_args());
        let mut quinn = broker
            .peer_process("quinn")?
            .ok_or_else(|| anyhow::anyhow!("missing Quinn"))?;
        quinn.args(cycle_args(&remy_id));

        let ((), (), stdout, remy_turns, sage_turns, quinn_turns) = tokio::try_join!(
            silent(remy),
            silent(sage),
            async {
                // The first acknowledgment is issued only after the role send commits.
                // Interrupt the lead at this boundary, before it receives the review.
                let mut lead = quinn
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()?;
                let mut input = lead.stdin.take().context("lead input")?;
                input.write_all(feature.as_bytes()).await?;
                drop(input);
                tokio::select! {
                    _ = lead.wait() => anyhow::bail!("lead exited before review"),
                    ack = acknowledgments.next() => { ack.context("lead acknowledgment")?; }
                }
                lead.kill().await?;
                // A new connector cannot take the prior connector's ten-second lease.
                let restart = tokio::time::sleep(Duration::from_secs(agent::CYCLE_RESTART_SECS));
                trace::verify_incomplete(&app, &operator).await?;
                restart.await;
                let mut replacement = broker.peer_process("quinn")?.context("lead restart")?;
                replacement.args(cycle_args(&remy_id));
                invoke_cycle(replacement, Some(&feature)).await
            },
            async { remy_acp.await? },
            async { sage_acp.await? },
            async { quinn_acp.await? },
        )?;
        without_private(stdout.as_bytes(), &feature);
        Ok::<_, anyhow::Error>((stdout, remy_turns, sage_turns, quinn_turns))
    };
    let (stdout, remy_turns, sage_turns, quinn_turns) = tokio::select! {
        _ = host.run() => anyhow::bail!("host stopped"),
        result = timeout(agent::CYCLE_BUDGET, cycle) => result.map_err(|_| {
            anyhow::anyhow!(
                "packaged review cycle exceeded {}s budget ({}s product deadline + {}s lead restart)",
                agent::CYCLE_BUDGET.as_secs(),
                agent::CYCLE_DEADLINE_SECS,
                agent::CYCLE_RESTART_SECS
            )
        })??,
    };

    ensure!(remy_turns.len() == 2, "expected two Remy ACP turns");
    ensure!(sage_turns.len() == 1, "expected one Sage ACP turn");
    ensure!(quinn_turns.len() == 1, "expected one Quinn ACP turn");
    ensure!(
        remy_turns[0].0.contains(feature.as_str()),
        "first Remy input missing feature text"
    );
    ensure!(
        sage_turns[0].0.contains(remy_turns[0].1.as_str()),
        "Sage input missing Remy implementation"
    );
    ensure!(
        remy_turns[1].0.contains(sage_turns[0].1.as_str()),
        "Remy revision input missing Sage feedback"
    );
    ensure!(quinn_turns[0].0 == remy_turns[1].1, "lead received the wrong revision");

    let document = parse_cycle(&stdout)?;
    let implementation_id = document["implementation_id"].as_str().context("implementation_id")?;
    let review_id = document["review_id"].as_str().context("review_id")?;
    let revision_id = document["revision_id"].as_str().context("revision_id")?;
    let reply_id = document["reply_id"].as_str().context("reply_id")?;
    for answer in [&remy_turns[0].1, &sage_turns[0].1, &remy_turns[1].1, &quinn_turns[0].1] {
        without_private(stdout.as_bytes(), answer);
    }

    let task = crate::handoff::automatic_task_id(review_id);
    let body = send(
        &app,
        &operator,
        WORK,
        "GetWork",
        &get(Some(task.clone())),
        StatusCode::OK,
    )
    .await?;
    without_private(&body, &feature);
    for answer in [&remy_turns[0].1, &sage_turns[0].1, &remy_turns[1].1] {
        without_private(&body, answer);
    }
    let read = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(read.work.status.as_deref(), Some("completed"));
    assert_eq!(read.work.holder_id.as_deref(), Some("sage"));
    assert_eq!(read.work.result_correlation_id.as_deref(), Some(review_id));
    let actors = setup.task_actors(&task).await?;
    assert_eq!(actors.first(), Some(&("service".into(), "team-private-offers".into())));
    assert!(actors.iter().skip(1).all(|(kind, id)| kind == "agent" && id == "sage"));

    let activity = operator.activity(&setup, &host).await?;
    let wire = activity.encode_to_vec();
    without_private(&wire, &feature);
    for answer in [&remy_turns[0].1, &sage_turns[0].1, &remy_turns[1].1, &quinn_turns[0].1] {
        without_private(&wire, answer);
    }
    assert_eq!(activity.entries.len(), 6);
    for entry in &activity.entries {
        // Only the final reply starts a lead turn. The two intermediate
        // replies are forwarded without prompting the lead.
        let prompted = entry.reply_to.is_none() || entry.reply_to.as_deref() == Some(revision_id);
        assert_eq!(entry.reserved_turns, Some(u32::from(prompted)));
        assert_eq!(entry.turn_limit, Some(3));
    }
    let forwarded = |id: &str| {
        activity
            .entries
            .iter()
            .find(|row| row.handoff_id.as_deref() == Some(id))
            .and_then(|row| row.forwarded_from.as_deref())
    };
    let implementation_reply = activity
        .entries
        .iter()
        .find(|row| row.reply_to.as_deref() == Some(implementation_id))
        .and_then(|row| row.handoff_id.as_deref())
        .context("implementation reply")?;
    assert_eq!(forwarded(review_id), Some(implementation_reply));
    assert_eq!(forwarded(revision_id), read.work.result_evidence_ref.as_deref());
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|row| row.forwarded_from.is_some())
            .count(),
        2
    );
    without_private(&wire, "cycle-review-");
    without_private(&wire, "cycle-revise-");
    without_private(&wire, "managed-reply-");
    assert!(
        activity
            .entries
            .iter()
            .all(|entry| entry.status.as_deref() == Some("acknowledged"))
    );
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(implementation_id)
            && entry.sender_agent_id.as_deref() == Some("quinn")
            && entry.recipient_agent_id.as_deref() == Some("remy")
    }));
    assert!(activity.entries.iter().any(|entry| {
        entry.reply_to.as_deref() == Some(implementation_id)
            && entry.sender_agent_id.as_deref() == Some("remy")
            && entry.recipient_agent_id.as_deref() == Some("quinn")
    }));
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(review_id)
            && entry.automatic_task_id.as_deref() == Some(task.as_str())
            && entry.sender_agent_id.as_deref() == Some("quinn")
            && entry.recipient_agent_id.as_deref() == Some("sage")
            && entry.requested_work.as_option().is_some_and(|terms| {
                terms.role_id.as_deref() == Some("reviewer")
                    && terms.budget == Some(3)
                    && terms.required_capabilities == ["verify"]
            })
    }));
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id == read.work.result_evidence_ref
            && entry.reply_to.as_deref() == Some(review_id)
            && entry.sender_agent_id.as_deref() == Some("sage")
            && entry.recipient_agent_id.as_deref() == Some("quinn")
    }));
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(revision_id)
            && entry.sender_agent_id.as_deref() == Some("quinn")
            && entry.recipient_agent_id.as_deref() == Some("remy")
    }));
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(reply_id)
            && entry.reply_to.as_deref() == Some(revision_id)
            && entry.sender_agent_id.as_deref() == Some("remy")
            && entry.recipient_agent_id.as_deref() == Some("quinn")
    }));

    let feedback_id = read.work.result_evidence_ref.as_deref().context("feedback")?;
    let trace = trace::verify_trace(
        &app,
        &operator,
        &setup,
        [
            implementation_id,
            implementation_reply,
            review_id,
            feedback_id,
            revision_id,
            reply_id,
        ],
        &activity,
    )
    .await?;
    for private in [
        &feature,
        &remy_turns[0].1,
        &sage_turns[0].1,
        &remy_turns[1].1,
        &quinn_turns[0].1,
    ] {
        without_private(&trace, private);
    }

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    drop(app);
    drop(host);
    service.drain().await?;

    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    {
        // Peer history alone cannot attest to a reviewer completing Work.
        let peer_only = setup.host().await?;
        let app = operator.router(&setup, &peer_only);
        let unavailable = trace::read_trace(&app, &operator, review_id, StatusCode::NOT_FOUND).await?;
        without_private(&unavailable, implementation_reply);
        without_private(&unavailable, feedback_id);
    }
    let host = setup.work_host_options(false, true).await?;
    let peers = host.register(&replacement).await?;
    let work = host.register_work(&replacement).await?;
    setup.js.query_account().await?;
    let app = operator.router(&setup, &host);
    let recovered = send(
        &app,
        &operator,
        WORK,
        "GetWork",
        &get(Some(task.clone())),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(GetWorkResponse::decode_from_slice(&recovered)?, read);

    let replay = async {
        let mut quinn = broker
            .peer_process("quinn")?
            .ok_or_else(|| anyhow::anyhow!("missing Quinn"))?;
        quinn.args(cycle_args(&remy_id));
        let repeated = super::super::packaged_tests::invoke(quinn, Some(&feature)).await?;
        assert_eq!(repeated, stdout);
        without_private(repeated.as_bytes(), &feature);

        let mut quinn = broker
            .peer_process("quinn")?
            .ok_or_else(|| anyhow::anyhow!("missing Quinn"))?;
        quinn.args(cycle_args(&remy_id));
        let rejected = run_command(quinn, Some("Revise the payment retry with a different feature body")).await?;
        ensure!(!rejected.status.success(), "changed terms reused cycle-1");
        without_private(&rejected.stdout, &feature);
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        _ = host.run() => anyhow::bail!("host stopped"),
        result = timeout(Duration::from_secs(30), replay) => result??,
    };

    assert_eq!(operator.activity(&setup, &host).await?.entries, activity.entries);
    assert_eq!(
        trace::read_trace(&app, &operator, review_id, StatusCode::OK).await?,
        trace
    );
    // The archived implementing Agent must disappear from the remaining
    // lead / reviewer exchange, including the link back to its private reply.
    setup.archive_agent("remy").await?;
    let denied = trace::read_trace(&app, &operator, review_id, StatusCode::NOT_FOUND).await?;
    without_private(&denied, implementation_reply);
    without_private(&denied, "remy");
    let visible = operator.activity(&setup, &host).await?;
    assert_eq!(visible.entries.len(), 2);
    assert!(visible.entries.iter().all(|row| row.forwarded_from.is_none()));
    without_private(&visible.encode_to_vec(), implementation_reply);

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
