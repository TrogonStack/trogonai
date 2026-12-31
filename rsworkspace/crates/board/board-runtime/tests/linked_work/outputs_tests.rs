use super::*;
use async_nats::jetstream::stream::DiscardPolicy;
use board_domain::artifact::{ArtifactKind, ArtifactRequest, NewArtifact};

fn outputs(title: &str) -> Vec<NewArtifact> {
    ["plan", "report"]
        .into_iter()
        .map(|name| NewArtifact {
            kind: ArtifactKind::Plan,
            name: name.into(),
            body: format!("{title} {name}"),
        })
        .collect()
}

async fn linked(store: &Store, owner: &Caller) -> Result<Issue> {
    let issue = setup(store, owner).await?;
    store
        .link_issue_work(
            BOARD,
            owner,
            LinkRequest {
                issue_id: &issue.id,
                task_id: TASK,
                kind: WorkKind::Execution,
                closes_issue: true,
                if_revision: issue.revision,
            },
            async |_, _, _| Ok(caller(false)),
        )
        .await?;
    write(store, owner, TaskCommand::Claim { lease_ms: 60_000 }, "claim").await?;
    Ok(issue)
}

#[tokio::test]
async fn task_outputs_recover_after_only_the_lease_completion_commits() -> Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let owner = caller(false);
    let issue = linked(&store, &owner).await?;
    let wanted = outputs("worker");

    let stream = js.get_stream("BOARD_EVENTS").await?;
    let info = stream.get_info().await?;
    let original = info.config;
    let mut limited = original.clone();
    limited.discard = DiscardPolicy::New;
    limited.max_messages = i64::try_from(info.state.messages)? + 1;
    js.update_stream(limited).await?;
    assert!(
        store
            .complete_task_with_artifacts(BOARD, &owner, &issue.id, TASK, 1, wanted.clone())
            .await
            .is_err()
    );
    assert!(
        store
            .thread_state(BOARD, THREAD)
            .await?
            .task()
            .unwrap()
            .status()
            .is_completed()
    );
    assert!(
        store
            .list_issue_artifacts(BOARD, &owner, &issue.id, 0, 10)
            .await?
            .0
            .is_empty()
    );
    assert_eq!(
        store.list_issue_work(BOARD, &owner, &issue.id).await?[0].state,
        WorkState::Active
    );
    drop(store);
    js.update_stream(original).await?;

    let reopened = Store::open(js).await?;
    write(&reopened, &owner, TaskCommand::Reopen, "reopen-before-recovery").await?;
    let later = reopened.create_issue(BOARD, &owner, issue.data.clone(), None).await?;
    reopened
        .link_issue_work(
            BOARD,
            &owner,
            LinkRequest {
                issue_id: &later.id,
                task_id: TASK,
                kind: WorkKind::Execution,
                closes_issue: true,
                if_revision: later.revision,
            },
            async |_, _, _| Ok(caller(false)),
        )
        .await?;
    let queue = TaskQueue::open(&reopened).await?;
    queue.tick(BOARD).await?;
    queue.tick(BOARD).await?;
    let (saved, _) = reopened.list_issue_artifacts(BOARD, &owner, &issue.id, 0, 10).await?;
    assert_eq!(
        saved
            .iter()
            .map(|item| item.content.as_option().unwrap())
            .collect::<Vec<_>>(),
        wanted.iter().collect::<Vec<_>>()
    );
    assert_eq!(
        reopened.list_issue_work(BOARD, &owner, &issue.id).await?[0].state,
        WorkState::Completed
    );

    assert_eq!(
        reopened.list_issue_work(BOARD, &owner, &later.id).await?[0].state,
        WorkState::Active
    );
    reopened
        .mutate_issue_artifact(
            BOARD,
            &owner,
            &issue.id,
            ArtifactRequest::Delete {
                number: 1,
                expected: Some(1),
            },
            None,
        )
        .await?;
    let receipt = reopened
        .complete_task_with_artifacts(BOARD, &owner, &issue.id, TASK, 1, wanted)
        .await?;
    assert_eq!(receipt, [1, 2]);
    assert_eq!(
        reopened
            .list_issue_artifacts(BOARD, &owner, &issue.id, 0, 10)
            .await?
            .0
            .len(),
        1
    );
    Ok(())
}

#[tokio::test]
async fn a_retried_completion_saves_outputs_once_after_only_the_thread_committed() -> Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let owner = caller(false);
    let issue = linked(&store, &owner).await?;
    let wanted = outputs("worker");

    let stream = js.get_stream("BOARD_EVENTS").await?;
    let info = stream.get_info().await?;
    let original = info.config;
    let mut limited = original.clone();
    limited.discard = DiscardPolicy::New;
    limited.max_messages = i64::try_from(info.state.messages)? + 1;
    js.update_stream(limited).await?;
    assert!(
        store
            .complete_task_with_artifacts(BOARD, &owner, &issue.id, TASK, 1, wanted.clone())
            .await
            .is_err()
    );
    assert!(
        store
            .thread_state(BOARD, THREAD)
            .await?
            .task()
            .unwrap()
            .status()
            .is_completed()
    );
    assert!(
        store
            .list_issue_artifacts(BOARD, &owner, &issue.id, 0, 10)
            .await?
            .0
            .is_empty()
    );
    js.update_stream(original).await?;

    for _ in 0..2 {
        let receipt = store
            .complete_task_with_artifacts(BOARD, &owner, &issue.id, TASK, 1, wanted.clone())
            .await?;
        assert_eq!(receipt, [1, 2]);
        let (saved, _) = store.list_issue_artifacts(BOARD, &owner, &issue.id, 0, 10).await?;
        assert_eq!(
            saved
                .iter()
                .map(|item| item.content.as_option().unwrap())
                .collect::<Vec<_>>(),
            wanted.iter().collect::<Vec<_>>()
        );
    }
    assert!(
        store
            .thread_state(BOARD, THREAD)
            .await?
            .task()
            .unwrap()
            .status()
            .is_completed()
    );
    Ok(())
}

#[tokio::test]
async fn racing_identical_completions_return_one_receipt() -> Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let owner = caller(false);
    let issue = linked(&store, &owner).await?;
    let wanted = outputs("worker");
    let barrier = tokio::sync::Barrier::new(2);
    let complete = async || {
        barrier.wait().await;
        store
            .complete_task_with_artifacts(BOARD, &owner, &issue.id, TASK, 1, wanted.clone())
            .await
    };
    let (left, right) = tokio::join!(complete(), complete());
    assert_eq!(left?, [1, 2]);
    assert_eq!(right?, [1, 2]);

    let stream = js.get_stream("BOARD_EVENTS").await?;
    let subject = format!("trogonai.board.v1.events.{BOARD}.thread.{THREAD}");
    let mut completions = 0;
    let mut next = 1;
    loop {
        let raw = match stream.get_first_raw_message_by_subject(&subject, next).await {
            Ok(raw) => raw,
            Err(error) if error.kind() == async_nats::jetstream::stream::RawMessageErrorKind::NoMessageFound => break,
            Err(error) => return Err(error.into()),
        };
        next = raw.sequence + 1;
        let event = <board_domain::thread::ThreadEvent as buffa::Message>::decode_from_slice(&raw.payload)?;
        if matches!(
            event
                .change()
                .and_then(|change| change.task_event())
                .and_then(|task| task.case()),
            Some(trogonai_board_threads_proto::threads::TaskEventCase::Completed(_))
        ) {
            completions += 1;
        }
    }
    assert_eq!(completions, 1);
    let (saved, _) = store.list_issue_artifacts(BOARD, &owner, &issue.id, 0, 10).await?;
    assert_eq!(saved.len(), wanted.len());
    Ok(())
}

#[tokio::test]
async fn competing_task_output_completions_bind_the_winning_contents() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let owner = caller(false);
    let issue = linked(&store, &owner).await?;
    let complete = |epoch, values| store.complete_task_with_artifacts(BOARD, &owner, &issue.id, TASK, epoch, values);
    assert!(complete(2, outputs("old lease")).await.is_err());
    let mut invalid = outputs("invalid");
    invalid[1].body.clear();
    assert!(complete(1, invalid).await.is_err());
    assert!(
        store
            .thread_state(BOARD, THREAD)
            .await?
            .task()
            .unwrap()
            .status()
            .is_claimed()
    );
    let (left, right) = tokio::join!(complete(1, outputs("left")), complete(1, outputs("right")));
    let winner = match (left, right) {
        (Ok(numbers), Err(_)) if numbers == [1, 2] => "left",
        (Err(_), Ok(numbers)) if numbers == [1, 2] => "right",
        other => panic!("expected one accepted completion, got {other:?}"),
    };
    assert_eq!(complete(1, outputs(winner)).await?, [1, 2]);
    let stream = broker.jetstream().await.get_stream("BOARD_EVENTS").await?;
    let raw = stream
        .get_last_raw_message_by_subject(&format!("trogonai.board.v1.events.{BOARD}.thread.{THREAD}"))
        .await?;
    let event = <board_domain::thread::ThreadEvent as buffa::Message>::decode_from_slice(&raw.payload)?;
    let mut visible = store
        .thread_state(BOARD, THREAD)
        .await?
        .visible_event(&event)?
        .into_inner();
    assert!(visible.completed_mut().unwrap().outputs.is_unset());
    let (saved, _) = store.list_issue_artifacts(BOARD, &owner, &issue.id, 0, 10).await?;
    assert_eq!(
        saved
            .into_iter()
            .map(|item| item.content.into_option().unwrap())
            .collect::<Vec<_>>(),
        outputs(winner)
    );
    Ok(())
}
