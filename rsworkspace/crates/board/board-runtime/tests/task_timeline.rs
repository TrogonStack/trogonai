#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;

use anyhow::Result;
use board_domain::{
    board::{AccessContext, BoardAction, Permission, Principal},
    task::TaskCommand,
    thread::{ActorProfile, Content, Labels, ThreadAction, ThreadCommand},
};
use board_runtime::{
    Store,
    access::Caller,
    tasks::{ClaimNext, TaskQueue},
    thread_history::{TaskTimeline, ThreadHistory},
};

const BOARD: &str = "brd_01jd0000000000000000000000";
const TASK: &str = "thr_01jd0000000000000000000001";
const NEED: &str = "thr_01jd0000000000000000000002";
/// The clock the lease commands run on, so a lease can expire without anyone waiting for it.
const LEASE_NOW: u64 = 1_000_000;
const LEASE: u64 = 1_000;
const HOUR: u64 = 3_600_000;

fn real_now() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap()
}

fn caller(name: &str) -> Caller {
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person(name.to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: [
                Permission::Read,
                Permission::Manage,
                Permission::Post,
                Permission::Label,
            ]
            .into(),
            delegated_cap: None,
        },
        profile_details: None,
        credential_until: None,
        profile: None,
        can_create_board: true,
    }
}

fn profile(name: &str) -> ActorProfile {
    ActorProfile {
        name: name.into(),
        avatar: Some(format!("https://avatars.example/{name}")),
        workflow_repository: None,
        workflow_repository_id: None,
    }
}

struct Board {
    server: common::Server,
    store: Store,
}

impl Board {
    async fn start() -> Result<Self> {
        let server = common::Server::start().await;
        let store = Store::open(server.jetstream().await).await?;
        store
            .mutate_board(BOARD, &caller("owner"), BoardAction::Create { name: "Times".into() })
            .await?;
        Ok(Self { server, store })
    }

    /// Runs one command and returns when each event on its thread was recorded, in milliseconds.
    async fn write(&self, actor: &str, profile: Option<ActorProfile>, action: ThreadAction) -> Result<Vec<u64>> {
        self.write_on(TASK, actor, profile, action).await
    }

    async fn write_on(
        &self,
        thread: &str,
        actor: &str,
        profile: Option<ActorProfile>,
        action: ThreadAction,
    ) -> Result<Vec<u64>> {
        let stream = self.server.jetstream().await.get_stream("BOARD_EVENTS").await?;
        let before = stream.get_info().await?.state.last_sequence;
        self.store
            .thread(
                BOARD,
                &ThreadCommand {
                    thread_id: thread.into(),
                    actor: actor.into(),
                    actor_profile: profile,
                    actor_is_workload: actor == "robot",
                    can_write_locked: true,
                    idempotency_key: None,
                    action,
                },
            )
            .await?;
        let mut times = Vec::new();
        for sequence in before + 1..=stream.get_info().await?.state.last_sequence {
            let message = stream.get_raw_message(sequence).await?;
            if message.subject.ends_with(thread) {
                times.push(u64::try_from(message.time.unix_timestamp_nanos() / 1_000_000)?);
            }
        }
        // Later events must land in a later millisecond for the assertions to tell them apart.
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        Ok(times)
    }

    async fn last_recorded(&self, thread: &str) -> Result<u64> {
        let stream = self.server.jetstream().await.get_stream("BOARD_EVENTS").await?;
        let subject = format!("trogonai.board.v1.events.{BOARD}.thread.{thread}");
        let message = stream.get_last_raw_message_by_subject(&subject).await?;
        Ok(u64::try_from(message.time.unix_timestamp_nanos() / 1_000_000)?)
    }

    async fn create(&self, thread: &str, needs: &[&str]) -> Result<Vec<u64>> {
        self.write_on(
            thread,
            "owner",
            None,
            ThreadAction::CreateTask {
                channel: "dev".into(),
                content: Content::default(),
                labels: Labels::new(),
                needs: needs.iter().map(|need| (*need).to_owned()).collect(),
                assignee: None,
            },
        )
        .await
    }

    async fn history(&self) -> Result<ThreadHistory> {
        self.store.read_thread_history(BOARD, &caller("owner"), TASK).await
    }

    async fn timeline(&self) -> Result<TaskTimeline> {
        Ok(self.history().await?.task_timeline.unwrap())
    }
}

fn task(command: TaskCommand, now_ms: u64) -> ThreadAction {
    ThreadAction::Task { command, now_ms }
}

fn claim(now_ms: u64) -> ThreadAction {
    task(TaskCommand::Claim { lease_ms: LEASE }, now_ms)
}

#[tokio::test]
async fn times_follow_a_task_through_claims_completion_and_reopening() -> Result<()> {
    let board = Board::start().await?;
    let created = board.create(TASK, &[]).await?[0];
    let timeline = board.timeline().await?;
    assert_eq!(timeline.created_at_ms, created);
    assert_eq!(timeline.started_at_ms, None);
    assert_eq!(timeline.state_changed_at_ms(LEASE_NOW), created);
    assert_eq!(timeline.worker, None);

    let claimed = board.write("robot", None, claim(LEASE_NOW)).await?[0];
    let timeline = board.timeline().await?;
    assert_eq!(timeline.started_at_ms, Some(claimed));
    assert_eq!(timeline.state_changed_at_ms(LEASE_NOW), claimed);
    let worker = timeline.worker.unwrap();
    assert_eq!((worker.id.as_str(), worker.is_workload), ("robot", Some(true)));

    for command in [
        TaskCommand::Renew {
            epoch: 1,
            lease_ms: LEASE + 1,
        },
        TaskCommand::Assign {
            assignee: Some("robot".into()),
        },
        TaskCommand::Assign { assignee: None },
        TaskCommand::RecordSession {
            epoch: 1,
            session: "session".into(),
        },
    ] {
        board.write("robot", None, task(command, LEASE_NOW)).await?;
        assert_eq!(board.timeline().await?.state_changed_at_ms(LEASE_NOW), claimed);
    }

    let completed = board
        .write("robot", None, task(TaskCommand::Complete { epoch: 1 }, LEASE_NOW))
        .await?[0];
    let timeline = board.timeline().await?;
    assert_eq!(timeline.created_at_ms, created);
    assert_eq!(timeline.started_at_ms, Some(claimed));
    assert_eq!(timeline.state_changed_at_ms(u64::MAX), completed);
    assert_eq!(
        timeline.worker.unwrap().id,
        "robot",
        "the lease is gone, the worker stays"
    );

    let reopened = board.write("owner", None, task(TaskCommand::Reopen, LEASE_NOW)).await?;
    assert_eq!(reopened.len(), 2, "reopening makes the task waiting, then ready");
    let timeline = board.timeline().await?;
    assert_eq!(timeline.created_at_ms, created);
    assert_eq!(timeline.started_at_ms, None);
    assert_eq!(timeline.state_changed_at_ms(LEASE_NOW), reopened[1]);

    let again = board.write("owner", None, claim(LEASE_NOW)).await?[0];
    let timeline = board.timeline().await?;
    assert_eq!(timeline.started_at_ms, Some(again));
    let worker = timeline.worker.unwrap();
    assert_eq!((worker.id.as_str(), worker.is_workload), ("owner", Some(false)));
    Ok(())
}

#[tokio::test]
async fn an_expired_claim_counts_from_its_expiry_before_and_after_the_event() -> Result<()> {
    let board = Board::start().await?;
    board.create(TASK, &[]).await?;
    let claimed = board.write("robot", None, claim(LEASE_NOW)).await?[0];
    let expiry = LEASE_NOW + LEASE;

    let history = board.history().await?;
    let (state, timeline) = (history.state.task().unwrap(), history.task_timeline.as_ref().unwrap());
    assert_eq!(state.queue_state_at(expiry - 1), "claimed");
    assert_eq!(timeline.state_changed_at_ms(expiry - 1), claimed);
    assert_eq!(state.queue_state_at(expiry), "ready");
    assert_eq!(timeline.state_changed_at_ms(expiry), expiry);

    let events = board
        .write("board", None, task(TaskCommand::Expire { epoch: 1 }, expiry + 5))
        .await?;
    assert_eq!(
        events.len(),
        2,
        "an expiry is recorded with the ready event that follows it"
    );
    let history = board.history().await?;
    let timeline = history.task_timeline.as_ref().unwrap();
    assert_eq!(history.state.task().unwrap().queue_state_at(expiry + 5), "ready");
    assert_eq!(timeline.state_changed_at_ms(expiry + 5), expiry);

    let reclaimed = board.write("owner", None, claim(expiry + 5)).await?[0];
    let timeline = board.timeline().await?;
    assert_eq!(
        timeline.started_at_ms,
        Some(claimed),
        "a reclaim does not restart the task"
    );
    assert_eq!(timeline.state_changed_at_ms(expiry + 6), reclaimed);
    assert_eq!(timeline.worker.unwrap().id, "owner");
    Ok(())
}

#[tokio::test]
async fn a_dependency_change_moves_the_time_only_when_it_moves_the_state() -> Result<()> {
    let board = Board::start().await?;
    board.create(NEED, &[]).await?;
    let created = board.create(TASK, &[NEED]).await?[0];
    board
        .write(
            "owner",
            None,
            task(
                TaskCommand::Assign {
                    assignee: Some("robot".into()),
                },
                LEASE_NOW,
            ),
        )
        .await?;
    assert_eq!(board.timeline().await?.state_changed_at_ms(LEASE_NOW), created);

    let queue = TaskQueue::open(&board.store).await?;
    for (command, state) in [
        (TaskCommand::Claim { lease_ms: LEASE }, "waiting"),
        (TaskCommand::Complete { epoch: 1 }, "ready"),
        (TaskCommand::Reopen, "waiting"),
    ] {
        let moves = !matches!(command, TaskCommand::Claim { .. });
        // The tick below expires leases by the real clock.
        board
            .write_on(NEED, "owner", None, task(command, real_now().saturating_add(HOUR)))
            .await?;
        queue.tick(BOARD).await?;
        let history = board.history().await?;
        assert_eq!(history.state.task().unwrap().queue_state_at(LEASE_NOW), state);
        let expected = if moves {
            board.last_recorded(TASK).await?
        } else {
            created
        };
        assert_eq!(history.task_timeline.unwrap().state_changed_at_ms(LEASE_NOW), expected);
    }
    Ok(())
}

#[tokio::test]
async fn a_worker_keeps_the_profile_it_last_wrote_with() -> Result<()> {
    let board = Board::start().await?;
    board.create(TASK, &[]).await?;
    board.write("robot", Some(profile("First")), claim(LEASE_NOW)).await?;
    board
        .write(
            "robot",
            Some(profile("Second")),
            task(
                TaskCommand::RecordSession {
                    epoch: 1,
                    session: "session".into(),
                },
                LEASE_NOW,
            ),
        )
        .await?;
    board
        .write("robot", None, task(TaskCommand::Complete { epoch: 1 }, LEASE_NOW))
        .await?;
    let history = board.history().await?;
    assert_eq!(
        history.task_timeline.unwrap().worker.unwrap().profile,
        Some(profile("Second"))
    );
    assert_eq!(history.claim_actor_profile, None, "reserved for workflow repositories");
    Ok(())
}

#[tokio::test]
async fn claim_next_records_the_profile_of_the_caller_that_won() -> Result<()> {
    let board = Board::start().await?;
    board.create(TASK, &[]).await?;
    let mut robot = caller("owner");
    robot.profile_details = Some(profile("Robot"));
    let request = ClaimNext {
        actor: robot.actor(),
        channel: "dev".into(),
        labels: Default::default(),
        lease_ms: 60_000,
        wait_ms: 0,
        idempotency_key: "claim".into(),
    };
    TaskQueue::open(&board.store)
        .await?
        .claim_next_checked(BOARD, &request, || async { Ok(robot.clone()) })
        .await?
        .unwrap();
    assert_eq!(board.timeline().await?.worker.unwrap().profile, Some(profile("Robot")));
    Ok(())
}
