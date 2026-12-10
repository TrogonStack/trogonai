use super::*;
use crate::{Store, test_support::Server};
use board_domain::board::{AccessContext, BoardAction, Principal};
use futures_util::StreamExt;

const BOARD: &str = "brd-01jd0000000000000000000000";

fn planner() -> Caller {
    Caller {
        profile_details: None,
        credential_until: None,
        can_create_board: true,
        profile: None,
        access: AccessContext {
            github: None,
            principal: Principal::Person("planner".to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: [Permission::Read, Permission::Post, Permission::Manage].into(),
            delegated_cap: None,
        },
    }
}

fn task(key: &str, text: &str, needs: &[&str]) -> PlanTask {
    PlanTask {
        key: Some(key.into()),
        text: text.into(),
        labels: Labels::new(),
        needs: needs.iter().map(|need| PlanNeed::Key((*need).into())).collect(),
        assignee: None,
    }
}

fn plan() -> Vec<PlanTask> {
    vec![task("review", "review work", &["work"]), task("work", "write", &[])]
}

fn fingerprint(channel: &str, tasks: &[PlanTask]) -> [u8; 32] {
    Sha256::digest(serde_json::to_vec(&(channel, tasks)).unwrap()).into()
}

async fn board(server: &Server) -> Store {
    let store = Store::open(server.jetstream().await).await.unwrap();
    store
        .mutate_board(BOARD, &planner(), BoardAction::Create { name: "Plans".into() })
        .await
        .unwrap();
    store
}

/// Every event appended to the board's `task_plan` streams.
async fn plan_events(store: &Store) -> Vec<TaskPlanRecorded> {
    let subject = format!("trogonai.board.v1.events.{BOARD}.task_plan.*");
    let mut names = store.stream().info_with_subjects(subject.clone()).await.unwrap();
    let mut subjects = Vec::new();
    while let Some(entry) = names.next().await {
        subjects.push(entry.unwrap().0);
    }
    let mut recorded = Vec::new();
    for subject in subjects {
        let id = subject.rsplit('.').next().unwrap().to_owned();
        let state = store
            .state::<TaskPlanState, TaskPlanEvent>(BOARD, Family::TaskPlan, &id)
            .await
            .unwrap();
        recorded.push(state.recorded().unwrap().clone());
    }
    recorded
}

fn is_key_conflict(error: &anyhow::Error) -> bool {
    plan_error(error) == Some(&PlanError::KeyConflict)
        && error.to_string() == "plan idempotency key reused for a different plan"
}

#[tokio::test]
async fn a_retried_plan_returns_the_recorded_threads() {
    let server = Server::start().await;
    let store = board(&server).await;
    let queue = TaskQueue::open(&store).await.unwrap();
    let caller = planner();

    let ids = queue.create_plan(BOARD, &caller, "dev", "p1", plan()).await.unwrap();
    assert_eq!(
        queue.create_plan(BOARD, &caller, "dev", "p1", plan()).await.unwrap(),
        ids
    );

    let recorded = plan_events(&store).await;
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].threads, ids);
    assert_eq!(recorded[0].fingerprint, fingerprint("dev", &plan()).to_vec());
    let review = store.thread_state(BOARD, &ids[0]).await.unwrap();
    assert!(review.task().unwrap().needs().contains(&ids[1]));
}

#[tokio::test]
async fn a_reused_key_with_another_plan_is_refused_and_records_nothing_new() {
    let server = Server::start().await;
    let store = board(&server).await;
    let queue = TaskQueue::open(&store).await.unwrap();
    let caller = planner();
    let ids = queue.create_plan(BOARD, &caller, "dev", "p1", plan()).await.unwrap();

    let other = vec![task("other", "something else", &[])];
    let error = queue.create_plan(BOARD, &caller, "dev", "p1", other).await.unwrap_err();
    assert!(is_key_conflict(&error), "{error:#}");
    let error = queue
        .create_plan(BOARD, &caller, "ops", "p1", plan())
        .await
        .unwrap_err();
    assert!(is_key_conflict(&error), "{error:#}");

    let recorded = plan_events(&store).await;
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].threads, ids);
}

#[tokio::test]
async fn concurrent_first_plans_with_one_key_settle_to_one_winner() {
    let server = Server::start().await;
    let store = board(&server).await;
    let queues = [
        TaskQueue::open(&store).await.unwrap(),
        TaskQueue::open(&store).await.unwrap(),
        TaskQueue::open(&store).await.unwrap(),
        TaskQueue::open(&store).await.unwrap(),
    ];
    let caller = planner();
    let barrier = tokio::sync::Barrier::new(queues.len());
    let run = async |queue: &TaskQueue<'_>| {
        barrier.wait().await;
        queue.create_plan(BOARD, &caller, "dev", "race", plan()).await
    };
    let (a, b, c, d) = tokio::join!(run(&queues[0]), run(&queues[1]), run(&queues[2]), run(&queues[3]));
    let ids = a.unwrap();
    assert_eq!(b.unwrap(), ids);
    assert_eq!(c.unwrap(), ids);
    assert_eq!(d.unwrap(), ids);
    let recorded = plan_events(&store).await;
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].threads, ids);
    for id in &ids {
        assert!(store.thread_state(BOARD, id).await.unwrap().task().is_some());
    }
}

#[tokio::test]
async fn concurrent_first_plans_with_different_fingerprints_leave_one_winner() {
    let server = Server::start().await;
    let store = board(&server).await;
    let first = TaskQueue::open(&store).await.unwrap();
    let second = TaskQueue::open(&store).await.unwrap();
    let caller = planner();
    let barrier = tokio::sync::Barrier::new(2);
    let run = async |queue: &TaskQueue<'_>, tasks: Vec<PlanTask>| {
        barrier.wait().await;
        queue.create_plan(BOARD, &caller, "dev", "race", tasks).await
    };
    let (a, b) = tokio::join!(run(&first, plan()), run(&second, vec![task("solo", "only one", &[])]));
    let (won, lost) = match (a, b) {
        (Ok(ids), Err(error)) | (Err(error), Ok(ids)) => (ids, error),
        (a, b) => panic!("expected one winner, got {a:?} and {b:?}"),
    };
    assert!(is_key_conflict(&lost), "{lost:#}");
    let recorded = plan_events(&store).await;
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].threads, won);
}
