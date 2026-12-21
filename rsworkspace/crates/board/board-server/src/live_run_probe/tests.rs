use super::*;

const NOW: u64 = 1_000_000;

fn task() -> api::Task {
    api::Task {
        state: "claimed".into(),
        session: Some("session-1".into()),
        lease: api::Lease {
            epoch: 3,
            holder: "worker".into(),
            expires_at_ms: NOW + 60_000,
            ..Default::default()
        }
        .into(),
        live_run: api::TaskLiveRun {
            machine: "runner-a".into(),
            agent: "acp-agent".into(),
            liveness: "running".into(),
            terminal: "sandbox-terminal:lease-1:shell".into(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    }
}

fn recorded() -> RecordedRun {
    RecordedRun::of("board", "task", &task(), NOW).unwrap()
}

fn reply(instance: &str) -> ProbeReply {
    ProbeReply {
        nonce: "nonce".into(),
        board: "board".into(),
        task: "task".into(),
        epoch: 3,
        holder: "worker".into(),
        session: "session-1".into(),
        machine: "runner-a".into(),
        agent: "acp-agent".into(),
        terminal: "sandbox-terminal:lease-1:shell".into(),
        instance: instance.into(),
    }
}

fn refusal(outcome: Outcome) -> Option<Refusal> {
    match outcome {
        Outcome::Refused { reason, .. } => Some(reason),
        Outcome::Verified { .. } => None,
    }
}

#[test]
fn one_matching_process_verifies_the_recorded_run() {
    let outcome = judge(&recorded(), "nonce", &[Some(reply("p1")), Some(reply("p1"))], NOW);
    assert_eq!(
        serde_json::to_value(outcome).unwrap(),
        serde_json::json!({
            "verified": true,
            "epoch": "3",
            "session": "session-1",
            "terminal": "sandbox-terminal:lease-1:shell",
            "instance": "p1",
            "checkedAtMs": NOW.to_string(),
        })
    );
}

#[test]
fn silence_is_unavailable() {
    assert_eq!(
        refusal(judge(&recorded(), "nonce", &[], NOW)),
        Some(Refusal::Unavailable)
    );
}

#[test]
fn two_processes_answering_for_one_run_conflict() {
    let replies = [Some(reply("p1")), Some(reply("p2"))];
    assert_eq!(
        refusal(judge(&recorded(), "nonce", &replies, NOW)),
        Some(Refusal::Conflict)
    );
}

#[test]
fn any_differing_or_unreadable_reply_is_a_mismatch() {
    let changes: [fn(&mut ProbeReply); 10] = [
        |r| r.nonce = "replayed".into(),
        |r| r.board = "other".into(),
        |r| r.task = "other".into(),
        |r| r.epoch = 2,
        |r| r.holder = "impostor".into(),
        |r| r.session = "session-0".into(),
        |r| r.machine = "runner-b".into(),
        |r| r.agent = "other-agent".into(),
        |r| r.terminal = "sandbox-terminal:lease-2:shell".into(),
        |r| r.instance = String::new(),
    ];
    for change in changes {
        let mut wrong = reply("p1");
        change(&mut wrong);
        let replies = [Some(reply("p1")), Some(wrong.clone())];
        assert_eq!(
            refusal(judge(&recorded(), "nonce", &replies, NOW)),
            Some(Refusal::Mismatch),
            "{wrong:?}"
        );
    }
    let replies = [Some(reply("p1")), None];
    assert_eq!(
        refusal(judge(&recorded(), "nonce", &replies, NOW)),
        Some(Refusal::Mismatch)
    );
}

#[test]
fn only_a_running_live_run_under_a_live_claim_is_probed() {
    let changes: [fn(&mut api::Task); 5] = [
        |t| t.state = "ready".into(),
        |t| t.session = None,
        |t| t.lease.as_option_mut().unwrap().expires_at_ms = NOW,
        |t| t.live_run.as_option_mut().unwrap().liveness = "stopped".into(),
        |t| t.live_run = Default::default(),
    ];
    for change in changes {
        let mut task = task();
        change(&mut task);
        assert_eq!(RecordedRun::of("board", "task", &task, NOW), None, "{task:?}");
    }
}

#[test]
fn replies_count_only_while_the_same_run_is_still_recorded() {
    let replies = [Some(reply("p1"))];
    let before = recorded();
    // A renewal only moves the lease's expiry: still the same run.
    let mut renewed = task();
    renewed.lease.as_option_mut().unwrap().expires_at_ms = NOW + 120_000;
    let renewed = RecordedRun::of("board", "task", &renewed, NOW + 61_000);
    assert_eq!(refusal(settle(&before, renewed.as_ref(), "nonce", &replies, NOW)), None);
    // The claim ended or its lease expired while the probe was out.
    assert_eq!(
        refusal(settle(&before, None, "nonce", &replies, NOW)),
        Some(Refusal::NotRunning)
    );
    let expired = RecordedRun::of("board", "task", &task(), NOW + 60_000);
    assert_eq!(
        refusal(settle(&before, expired.as_ref(), "nonce", &replies, NOW)),
        Some(Refusal::NotRunning)
    );
    // A new claim, session or terminal was recorded meanwhile, even one the
    // replies happen to match.
    let changes: [fn(&mut RecordedRun); 3] = [
        |r| r.epoch += 1,
        |r| r.session = "session-2".into(),
        |r| r.terminal = "sandbox-terminal:lease-1:other".into(),
    ];
    for change in changes {
        let mut after = recorded();
        change(&mut after);
        let mut matching = reply("p1");
        (matching.epoch, matching.session, matching.terminal) =
            (after.epoch, after.session.clone(), after.terminal.clone());
        let outcome = settle(&before, Some(&after), "nonce", &[Some(matching)], NOW);
        assert_eq!(refusal(outcome), Some(Refusal::Mismatch), "{after:?}");
    }
}

#[tokio::test]
async fn a_worker_that_never_replies_ends_the_ask_within_its_bound() {
    let server = board_runtime::test_support::Server::start().await;
    let nats = server.jetstream().await.client();
    let subject = probe_subject("board", "task");
    // Something takes the probe and never answers it.
    let _silent = nats.subscribe(subject.clone()).await.unwrap();
    nats.flush().await.unwrap();
    let request = ProbeRequest {
        nonce: "nonce".into(),
        board: "board".into(),
        task: "task".into(),
    };
    let started = tokio::time::Instant::now();
    let replies = ask(
        &nats,
        subject,
        &request,
        Duration::from_millis(300),
        Duration::from_millis(100),
    )
    .await
    .unwrap();
    assert!(replies.is_empty());
    let elapsed = started.elapsed();
    assert!(
        elapsed >= Duration::from_millis(300) && elapsed < Duration::from_secs(2),
        "{elapsed:?}"
    );
}
