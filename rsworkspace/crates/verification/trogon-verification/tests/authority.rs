use anyhow::{Context as _, Result};
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
use trogon_verification::{
    AppendError, Journal, Principal, Project, Repository, Service, Stored,
    wire::{command::Action, *},
};

#[derive(Default)]
struct TestJournal {
    records: Mutex<Vec<Stored>>,
    lose_reply: AtomicBool,
}

impl Journal for &TestJournal {
    async fn read(&self, _project: &str) -> Result<Vec<Stored>> {
        Ok(self.records.lock().ok().context("records")?.clone())
    }
    async fn append(
        &self,
        _project: &str,
        kind: &str,
        key: &str,
        head: u64,
        bytes: Vec<u8>,
    ) -> Result<u64, AppendError> {
        tokio::task::yield_now().await;
        let mut records = self
            .records
            .lock()
            .map_err(|_| AppendError::Unavailable("records".into()))?;
        if records.last().map_or(0, |r| r.sequence) != head {
            return Err(AppendError::Conflict);
        }
        let sequence = head + 3;
        records.push(Stored {
            kind: kind.into(),
            key: key.into(),
            bytes,
            sequence,
        });
        if self.lose_reply.swap(false, Ordering::SeqCst) {
            return Err(AppendError::Unknown("lost".into()));
        }
        Ok(sequence)
    }
}
impl Repository for &TestJournal {
    async fn verify_pin(&self, _: &str, _: &ObjectPin) -> Result<()> {
        anyhow::bail!("no objects staged")
    }
}

const OWNER: Principal<'static> = Principal {
    actor: "owner",
    role: "owner",
    project: "demo",
};

fn register(id: &str) -> Command {
    Command {
        project: "demo".into(),
        id: id.into(),
        kind: "project".into(),
        key: "scope".into(),
        correlation: "rule".into(),
        cause: "request".into(),
        action: Some(Action::RegisterProject(RegisterProject {
            name: "demo".into(),
            source_scope: "scheduler".into(),
            policy: "one".into(),
        })),
        ..Default::default()
    }
}

#[tokio::test]
async fn readback_recovers_the_original_result_after_acknowledgement_loss() -> Result<()> {
    let store = TestJournal::default();
    let service = Service::new(&store);
    let mut a = register("one");
    store.lose_reply.store(true, Ordering::SeqCst);
    let first = service.submit(OWNER, &a).await?;
    assert_eq!(first.sequence, 3);
    let mut revoked = register("two");
    revoked.expected_version = 1;
    revoked.action = Some(Action::WithdrawEvidence(WithdrawEvidence {
        target: "one".into(),
        reason: "obsolete".into(),
    }));
    service.submit(OWNER, &revoked).await?;
    assert_eq!(first, service.submit(OWNER, &a).await?);
    a.expected_version = 2;
    assert!(service.submit(OWNER, &a).await.is_err());
    assert!(
        service
            .submit(
                Principal {
                    role: "author",
                    ..OWNER
                },
                &revoked
            )
            .await
            .is_err()
    );
    assert!(
        service
            .submit(
                Principal {
                    project: "other",
                    ..OWNER
                },
                &revoked
            )
            .await
            .is_err()
    );
    let state = service.load("demo").await?;
    assert_eq!(state.head, 6);
    assert_eq!(state.position, 2);
    assert!(state.withdrawn.contains("one"));
    Ok(())
}

#[tokio::test]
async fn contested_commands_redecide_without_rebasing_the_callers_guard() -> Result<()> {
    let journal = TestJournal::default();
    let service = Service::new(&journal);
    let (a, b) = (register("a"), register("b"));
    let (x, y) = tokio::try_join!(service.submit(OWNER, &a), service.submit(OWNER, &b))?;
    assert_ne!(x.event.is_empty(), y.event.is_empty());
    assert_eq!(x, service.submit(OWNER, &a).await?);
    assert_eq!(y, service.submit(OWNER, &b).await?);
    let state = service.load("demo").await?;
    assert_eq!(state.version("project", "scope"), 1);
    assert_eq!(state.position, 2);
    let mut original = (&journal).read("demo").await?;
    assert_eq!(original[1].kind, "result");
    assert!(Project::replay("demo", &original[1..]).is_err());
    assert!(Project::replay("other", &original).is_err());
    original[0].sequence = 2;
    assert!(Project::replay("demo", &original).is_err());
    Ok(())
}

#[tokio::test]
async fn same_command_race_has_one_immutable_result() -> Result<()> {
    let store = TestJournal::default();
    let service = Service::new(&store);
    let cmd = register("once");
    let (x, y) = tokio::try_join!(service.submit(OWNER, &cmd), service.submit(OWNER, &cmd))?;
    assert_eq!(x, y);
    assert_eq!((&store).read("demo").await?.len(), 1);
    let mut incomplete = register("no-object");
    incomplete.pins.push(ObjectPin::default());
    assert!(service.submit(OWNER, &incomplete).await.is_err());
    assert_eq!((&store).read("demo").await?.len(), 1);
    Ok(())
}
