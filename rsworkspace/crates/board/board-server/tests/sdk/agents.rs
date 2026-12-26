use super::{api, task_lists_tests::Fixture};
use anyhow::Result;
use board_client::BoardClient;
use connectrpc::ErrorCode;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;

/// A start for the done range that takes in every task.
const EVER: u64 = 1;

impl Fixture {
    fn request(&self, done_since_ms: u64, limit: u32) -> api::GetBoardAgentsRequest {
        api::GetBoardAgentsRequest {
            board_id: self.board.clone(),
            done_since_ms,
            limit,
            ..Default::default()
        }
    }

    async fn agents(&self, client: &BoardClient) -> Result<api::BoardAgents> {
        Ok(client.get_board_agents(self.request(EVER, 0)).await?.into_owned())
    }

    /// Presence and lease expiry happen beside the calls that cause them.
    async fn agents_when(&self, what: &str, ready: impl Fn(&api::BoardAgents) -> bool) -> Result<api::BoardAgents> {
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let agents = self.agents(&self.owner).await?;
            if ready(&agents) {
                return Ok(agents);
            }
            anyhow::ensure!(Instant::now() < end, "never saw {what}: {agents:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn claim_next(&self, client: &BoardClient, channel: &str, wait_ms: u64) -> Result<Option<String>> {
        let response = client
            .claim_next(api::ClaimNextRequest {
                board_id: self.board.clone(),
                channel: channel.into(),
                lease_ms: 60_000,
                wait_ms,
                ..Default::default()
            })
            .await?
            .into_owned();
        Ok(response.claimed.into_option().and_then(|claimed| claimed.task_id))
    }
}

fn ids(group: &api::TaskGroup) -> Vec<&str> {
    group
        .tasks
        .iter()
        .map(|entry| entry.task.as_option().unwrap().id.as_str())
        .collect()
}

#[tokio::test]
async fn a_task_moves_through_the_groups_with_its_times_and_worker() -> Result<()> {
    let fixture = Fixture::start().await?;
    let task = fixture.create("dev").await?;
    let agents = fixture.agents(&fixture.owner).await?;
    assert_eq!(agents.queued_total, 1);
    assert_eq!(
        (agents.working.total, agents.attention.total, agents.done.total),
        (0, 0, 0)
    );
    assert_eq!(agents.median_turnaround_ms, None);
    assert_eq!(agents.board_id, fixture.board);

    let epoch = fixture.claim(&fixture.machine, &task, 60_000).await?.to_string();
    let agents = fixture.agents(&fixture.owner).await?;
    assert_eq!(ids(&agents.working), [task.as_str()]);
    assert_eq!((agents.queued_total, agents.attention.total), (0, 0));
    let entry = agents.working.tasks[0].clone();
    let started = entry.started_at_ms.unwrap();
    assert!(entry.created_at_ms <= started && entry.state_changed_at_ms == started);
    let worker = entry.worker.as_option().unwrap();
    assert_eq!((worker.id.as_str(), worker.workload), ("machine", Some(true)));

    let lease = |action: &str, extra: Value| {
        let mut body = extra;
        body["epoch"] = json!(epoch);
        body["session"] = json!("session");
        json!({ action: body })
    };
    let far = (agents.as_of_ms + 60_000).to_string();
    fixture
        .change(&fixture.machine, Some(&task), lease("recordSession", json!({})))
        .await?;
    fixture
        .change(
            &fixture.machine,
            Some(&task),
            lease(
                "requestPermission",
                json!({"toolCall": "call", "requestId": "first", "expiresAtMs": far,
                    "options": [{"optionId": "yes", "label": "Allow", "kind": "allow_once"}]}),
            ),
        )
        .await?;
    let agents = fixture.agents(&fixture.owner).await?;
    assert_eq!(ids(&agents.attention), [task.as_str()]);
    assert_eq!(agents.working.total, 0, "a task is in one group only");
    assert_eq!(agents.attention.tasks[0].state_changed_at_ms, started);

    fixture
        .change(
            &fixture.owner,
            Some(&task),
            lease(
                "answerPermission",
                json!({"toolCall": "call", "requestId": "first", "optionId": "yes"}),
            ),
        )
        .await?;
    let agents = fixture.agents(&fixture.owner).await?;
    assert_eq!(ids(&agents.working), [task.as_str()]);
    assert_eq!(agents.attention.total, 0);

    fixture
        .change(&fixture.machine, Some(&task), json!({"complete": {"epoch": epoch}}))
        .await?;
    let agents = fixture.agents(&fixture.owner).await?;
    assert_eq!(ids(&agents.done), [task.as_str()]);
    let entry = &agents.done.tasks[0];
    assert_eq!(entry.started_at_ms, Some(started));
    assert!(entry.task.as_option().unwrap().lease.as_option().is_none());
    assert_eq!(entry.worker.as_option().unwrap().id, "machine");
    assert_eq!(agents.median_turnaround_ms, Some(entry.state_changed_at_ms - started));

    let listed = fixture
        .owner
        .list_tasks(api::ListTasksRequest {
            board_id: fixture.board.clone(),
            state: Some("completed".into()),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(
        listed.tasks, agents.done.tasks,
        "both reads project a task the same way"
    );
    Ok(())
}

#[tokio::test]
async fn an_expired_claim_is_queued_from_its_expiry() -> Result<()> {
    let fixture = Fixture::start().await?;
    let task = fixture.create("dev").await?;
    let claimed = fixture
        .change(&fixture.machine, Some(&task), json!({"claim": {"leaseMs": "50"}}))
        .await?;
    let expiry = claimed.lease.as_option().unwrap().expires_at_ms;
    let agents = fixture
        .agents_when("the expired claim in the queue", |agents| agents.queued_total == 1)
        .await?;
    assert_eq!((agents.working.total, agents.attention.total), (0, 0));
    let listed = fixture
        .owner
        .list_tasks(api::ListTasksRequest {
            board_id: fixture.board.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(listed.tasks[0].task.as_option().unwrap().state, "ready");
    assert_eq!(listed.tasks[0].state_changed_at_ms, expiry);
    assert!(agents.as_of_ms >= expiry);
    Ok(())
}

#[tokio::test]
async fn blocked_and_failed_tasks_need_attention_and_canceled_ones_do_not() -> Result<()> {
    let fixture = Fixture::start().await?;
    let blocked = fixture.create("dev").await?;
    fixture
        .change(
            &fixture.owner,
            Some(&blocked),
            json!({"block": {"reason": "needs a key"}}),
        )
        .await?;
    let failed = fixture.create("dev").await?;
    let epoch = fixture.claim(&fixture.owner, &failed, 60_000).await?.to_string();
    fixture
        .change(
            &fixture.owner,
            Some(&failed),
            json!({"fail": {"epoch": epoch, "reason": "broke"}}),
        )
        .await?;
    let canceled = fixture.create("dev").await?;
    fixture
        .change(&fixture.owner, Some(&canceled), json!({"cancel": {}}))
        .await?;
    let agents = fixture.agents(&fixture.owner).await?;
    assert_eq!(
        ids(&agents.attention),
        [failed.as_str(), blocked.as_str()],
        "newest state change first"
    );
    assert_eq!(
        (agents.working.total, agents.done.total, agents.queued_total),
        (0, 0, 0)
    );
    Ok(())
}

#[tokio::test]
async fn done_covers_its_range_and_totals_count_past_the_limit() -> Result<()> {
    let fixture = Fixture::start().await?;
    let mut completed = Vec::new();
    for _ in 0..4 {
        completed.push(fixture.complete("dev").await?);
    }
    completed.reverse();
    let all = fixture.agents(&fixture.owner).await?;
    assert_eq!(ids(&all.done), completed);

    let limited = fixture
        .owner
        .get_board_agents(fixture.request(EVER, 1))
        .await?
        .into_owned();
    assert_eq!(ids(&limited.done), completed[..1]);
    assert_eq!(limited.done.total, 4);
    let mut turnarounds: Vec<_> = all
        .done
        .tasks
        .iter()
        .map(|entry| entry.state_changed_at_ms - entry.started_at_ms.unwrap())
        .collect();
    turnarounds.sort_unstable();
    assert_eq!(
        limited.median_turnaround_ms,
        Some(turnarounds[1].midpoint(turnarounds[2])),
        "the median covers tasks past the limit"
    );

    let boundary = all.done.tasks[1].state_changed_at_ms;
    let since = |ms| fixture.owner.get_board_agents(fixture.request(ms, 0));
    assert_eq!(ids(&since(boundary).await?.into_owned().done), completed[..2]);
    assert_eq!(ids(&since(boundary + 1).await?.into_owned().done), completed[..1]);

    for invalid in [fixture.request(0, 0), fixture.request(EVER, 501)] {
        let error = fixture.owner.get_board_agents(invalid).await.unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
    }
    Ok(())
}

#[tokio::test]
async fn an_idle_agent_is_available_until_it_wins_a_task() -> Result<()> {
    let fixture = Fixture::start().await?;
    assert_eq!(fixture.claim_next(&fixture.machine, "dev", 0).await?, None);
    let agents = fixture
        .agents_when("the idle agent", |agents| !agents.available.is_empty())
        .await?;
    let [agent] = agents.available.as_slice() else {
        anyhow::bail!("expected one agent: {:?}", agents.available);
    };
    let actor = agent.actor.as_option().unwrap();
    assert_eq!((actor.id.as_str(), actor.workload), ("machine", Some(true)));
    assert_eq!(agent.channel, "dev");
    assert!(agent.seen_at_ms <= agents.as_of_ms);

    let task = fixture.create("dev").await?;
    assert_eq!(
        fixture.claim_next(&fixture.machine, "dev", 0).await?.as_deref(),
        Some(task.as_str())
    );
    let agents = fixture
        .agents_when("the agent leave", |agents| agents.available.is_empty())
        .await?;
    assert_eq!(ids(&agents.working), [task.as_str()]);
    Ok(())
}

#[tokio::test]
async fn an_agent_goes_by_its_profile_while_idle_working_and_done() -> Result<()> {
    let fixture = Fixture::start().await?;
    let named = |actor: &api::BoardActor| (actor.id.clone(), actor.name.clone());
    let scout = ("machine+scout".to_owned(), Some("scout".to_owned()));

    assert_eq!(fixture.claim_next(&fixture.scout, "dev", 0).await?, None);
    let agents = fixture
        .agents_when("the idle agent", |agents| !agents.available.is_empty())
        .await?;
    assert_eq!(named(agents.available[0].actor.as_option().unwrap()), scout);

    let task = fixture.create("dev").await?;
    let epoch = fixture.claim(&fixture.scout, &task, 60_000).await?;
    let agents = fixture.agents(&fixture.owner).await?;
    assert_eq!(named(agents.working.tasks[0].worker.as_option().unwrap()), scout);

    fixture
        .change(
            &fixture.scout,
            Some(&task),
            json!({"complete": {"epoch": epoch.to_string()}}),
        )
        .await?;
    let agents = fixture.agents(&fixture.owner).await?;
    assert_eq!(named(agents.done.tasks[0].worker.as_option().unwrap()), scout);
    Ok(())
}

#[tokio::test]
async fn a_channel_the_reader_cannot_read_is_left_out() -> Result<()> {
    let fixture = Fixture::start().await?;
    let visible = fixture.complete("dev").await?;
    fixture.complete("secret").await?;
    fixture.create("secret").await?;
    let working = fixture.create("secret").await?;
    fixture.claim(&fixture.owner, &working, 60_000).await?;
    let blocked = fixture.create("secret").await?;
    fixture
        .change(&fixture.owner, Some(&blocked), json!({"block": {"reason": "hidden"}}))
        .await?;
    assert_eq!(fixture.claim_next(&fixture.machine, "dev", 0).await?, None);
    fixture
        .change(
            &fixture.owner,
            None,
            json!({"create": {"post": {"channel": "vault", "content": {"markdown": "x"}}, "assignee": "machine"}}),
        )
        .await?;
    assert_eq!(fixture.claim_next(&fixture.owner, "vault", 0).await?, None);

    let everything = fixture
        .agents_when("both idle agents", |agents| agents.available.len() == 2)
        .await?;
    assert_eq!(everything.done.total, 2);
    assert_eq!((everything.working.total, everything.attention.total), (1, 1));
    assert_eq!(everything.queued_total, 2);

    let agents = fixture.agents(&fixture.observer).await?;
    assert_eq!(ids(&agents.done), [visible.as_str()]);
    assert_eq!(agents.done.total, 1);
    assert_eq!(
        (agents.working.total, agents.attention.total, agents.queued_total),
        (0, 0, 0)
    );
    let channels: Vec<_> = agents.available.iter().map(|agent| agent.channel.as_str()).collect();
    assert_eq!(channels, ["dev"]);
    Ok(())
}
