use std::time::Duration;

use board_domain::{
    board::{AccessContext, BoardAction, Grant, Grantee, Permission, Principal},
    thread::{ActorProfile, Content, Labels, ThreadAction, ThreadCommand},
};
use tokio::time::Instant;

use super::*;
use crate::{
    access::Caller,
    clock::clock_ms,
    tasks::{ClaimNext, TaskQueue},
    test_support::Server,
};

const BOARD: &str = "brd_01jd0000000000000000000000";
const TASK: &str = "thr_01jd0000000000000000000001";

struct Fixture {
    server: Server,
    store: Store,
    robot: Caller,
}

impl Fixture {
    async fn start() -> Result<Self> {
        let server = Server::start().await;
        let store = Store::open(server.jetstream().await).await?;
        let access = |principal| AccessContext {
            github: None,
            principal,
            groups: Default::default(),
            role_cap: [Permission::Read, Permission::Manage, Permission::Post].into(),
            delegated_cap: None,
        };
        let owner = Caller {
            access: access(Principal::Person("owner".to_owned().try_into()?)),
            profile_details: None,
            credential_until: None,
            profile: None,
            can_create_board: true,
        };
        store
            .mutate_board(BOARD, &owner, BoardAction::Create { name: "Agents".into() })
            .await?;
        store
            .mutate_board(
                BOARD,
                &owner,
                BoardAction::Grant(Grant {
                    id: "robot".into(),
                    pattern: "*".to_owned().try_into()?,
                    grantee: Grantee::Everyone,
                    permissions: [Permission::Read, Permission::Post].into(),
                }),
            )
            .await?;
        let robot = Caller {
            access: access(Principal::Workload("robot".to_owned().try_into()?)),
            profile_details: Some(ActorProfile {
                name: "Robot".into(),
                avatar: Some("https://avatars.example/robot".into()),
                workflow_repository: None,
                workflow_repository_id: None,
            }),
            ..owner
        };
        Ok(Self { server, store, robot })
    }

    async fn create_task(&self) -> Result<()> {
        self.store
            .thread(
                BOARD,
                &ThreadCommand {
                    thread_id: TASK.into(),
                    actor: "owner".into(),
                    actor_profile: None,
                    actor_is_workload: false,
                    can_write_locked: false,
                    idempotency_key: None,
                    action: ThreadAction::CreateTask {
                        channel: "dev".into(),
                        content: Content::default(),
                        labels: Labels::new(),
                        needs: Default::default(),
                        assignee: None,
                    },
                },
            )
            .await?;
        Ok(())
    }

    /// Polls once as the robot, and reports whether it won a task.
    async fn poll(&self, key: &str, wait_ms: u64) -> Result<bool> {
        Ok(TaskQueue::open(&self.store)
            .await?
            .claim_next_checked(BOARD, &request(key, wait_ms), || async { Ok(self.robot.clone()) })
            .await?
            .is_some())
    }

    async fn available_at(&self, now_ms: u64) -> Result<Vec<AvailableAgent>> {
        self.store
            .available_agents(BOARD, |channel| channel.as_str() == "dev", now_ms)
            .await
    }

    /// The entries of `BOARD`, by claim key, with whether their call is still open.
    async fn entries(&self) -> Result<BTreeMap<String, bool>> {
        let bucket = self.store.presence_bucket().await?;
        let mut entries = BTreeMap::new();
        for key in keys_under(bucket, &format!("v1.{BOARD}")).await? {
            if let Some((_, found)) = entry(bucket, &format!("v1.{BOARD}.{key}")).await? {
                entries.insert(key.rsplit('.').next().unwrap().to_owned(), found.waiting);
            }
        }
        Ok(entries)
    }

    /// Presence is written beside the claim, so a test waits for it to settle.
    async fn settle(&self, expected: &[(&str, bool)]) -> Result<()> {
        let expected = expected
            .iter()
            .map(|(key, waiting)| Ok((crate::tasks::claim_id(&request(key, 0))?, *waiting)))
            .collect::<Result<BTreeMap<_, _>>>()?;
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            let entries = self.entries().await?;
            if entries == expected {
                return Ok(());
            }
            assert!(Instant::now() < end, "expected {expected:?}, found {entries:?}");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

fn request(key: &str, wait_ms: u64) -> ClaimNext {
    ClaimNext {
        actor: "robot".into(),
        channel: "dev".into(),
        labels: [("lang".to_owned(), "rust".to_owned())]
            .into_iter()
            .filter(|_| key.starts_with("labelled"))
            .collect(),
        lease_ms: 60_000,
        wait_ms,
        idempotency_key: key.into(),
    }
}

#[tokio::test]
async fn an_idle_poll_is_available_until_thirty_seconds_after_it_asked() -> Result<()> {
    let fixture = Fixture::start().await?;
    let before = clock_ms()?;
    assert!(!fixture.poll("labelled", 0).await?);
    let after = clock_ms()?;
    fixture.settle(&[("labelled", false)]).await?;

    let agents = fixture.available_at(after).await?;
    let [agent] = agents.as_slice() else {
        panic!("expected one agent, found {agents:?}");
    };
    let seen = agent.seen_at_ms;
    assert!((before..=after).contains(&seen));
    assert_eq!(
        *agent,
        AvailableAgent {
            actor: "robot".into(),
            name: Some("Robot".into()),
            avatar: Some("https://avatars.example/robot".into()),
            is_workload: true,
            channel: "dev".into(),
            labels: [("lang".to_owned(), "rust".to_owned())].into(),
            seen_at_ms: seen,
        }
    );
    assert_eq!(fixture.available_at(seen + 29_999).await?.len(), 1);
    assert!(fixture.available_at(seen + 30_000).await?.is_empty());

    let unreadable = fixture.store.available_agents(BOARD, |_| false, after).await?;
    assert!(unreadable.is_empty());

    let mut stream = fixture
        .server
        .jetstream()
        .await
        .get_stream("KV_board-agent-presence")
        .await?;
    assert_eq!(stream.info().await?.config.max_age, Duration::from_secs(30));
    Ok(())
}

#[tokio::test]
async fn a_waiting_call_disappears_when_it_wins() -> Result<()> {
    let fixture = Fixture::start().await?;
    let assigned = async {
        fixture.settle(&[("waiting", true)]).await?;
        assert_eq!(fixture.available_at(clock_ms()?).await?.len(), 1);
        fixture.create_task().await
    };
    let (won, assigned) = tokio::join!(fixture.poll("waiting", 20_000), assigned);
    assigned?;
    assert!(won?);
    fixture.settle(&[]).await?;
    assert!(fixture.available_at(clock_ms()?).await?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_poll_that_wins_replaces_the_idle_poll_before_it() -> Result<()> {
    let fixture = Fixture::start().await?;
    assert!(!fixture.poll("first", 0).await?);
    fixture.settle(&[("first", false)]).await?;
    assert!(!fixture.poll("second", 0).await?);
    fixture.settle(&[("second", false)]).await?;
    fixture.create_task().await?;
    assert!(fixture.poll("third", 0).await?);
    fixture.settle(&[]).await?;
    Ok(())
}

#[tokio::test]
async fn two_workers_of_one_actor_do_not_remove_each_other() -> Result<()> {
    let fixture = Fixture::start().await?;
    let script = async {
        fixture.settle(&[("one", true)]).await?;
        assert!(!fixture.poll("two", 0).await?);
        fixture.settle(&[("one", true), ("two", false)]).await?;
        let agents = fixture.available_at(clock_ms()?).await?;
        assert_eq!(agents.len(), 1, "one entry per actor and channel: {agents:?}");

        fixture.create_task().await?;
        Ok::<_, anyhow::Error>(())
    };
    let (one_won, script) = tokio::join!(fixture.poll("one", 20_000), script);
    script?;
    assert!(one_won?);
    fixture.settle(&[("two", false)]).await?;
    assert_eq!(fixture.available_at(clock_ms()?).await?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn a_broken_presence_bucket_does_not_stop_a_claim() -> Result<()> {
    let fixture = Fixture::start().await?;
    // A stream that is not a bucket, under the name the bucket needs.
    fixture
        .server
        .jetstream()
        .await
        .create_stream(async_nats::jetstream::stream::Config {
            name: "KV_board-agent-presence".into(),
            subjects: vec!["not.a.bucket".into()],
            max_messages_per_subject: 5,
            ..Default::default()
        })
        .await?;
    assert!(!fixture.poll("idle", 0).await?);
    fixture.create_task().await?;
    assert!(fixture.poll("next", 0).await?);
    Ok(())
}

#[test]
fn the_newest_entry_of_an_actor_and_channel_is_the_one_reported() {
    let asked = WorkRequest {
        actor: "robot",
        channel: "dev",
        labels: &BTreeMap::new(),
    };
    let entry = |seen_at_ms| Entry::new(asked, None, true, seen_at_ms);
    assert!(
        entry(1_000).is_available_at(500),
        "a clock behind the writer still sees it"
    );
    assert!(entry(1_000).is_available_at(30_999));
    assert!(!entry(1_000).is_available_at(31_000));
}
