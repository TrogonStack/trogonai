use super::*;
use board_domain::watcher::{Target, Watcher};
use board_runtime::watchers::{DeliveryOutcome, Watchers, delivery_id};
use buffa::Message;
use futures_util::StreamExt;
use std::time::Duration;
use trogonai_proto::issues::v1;

fn proto_issue(issue: &board_domain::issue::Issue) -> v1::Issue {
    let status = match &issue.data.status {
        IssueStatus::Backlog => v1::__buffa::oneof::issue_status::Status::Backlog(Box::default()),
        IssueStatus::Todo => v1::__buffa::oneof::issue_status::Status::Todo(Box::default()),
        IssueStatus::InProgress => v1::__buffa::oneof::issue_status::Status::InProgress(Box::default()),
        IssueStatus::InReview => v1::__buffa::oneof::issue_status::Status::InReview(Box::default()),
        IssueStatus::Done => v1::__buffa::oneof::issue_status::Status::Done(Box::default()),
        IssueStatus::NotPlanned => v1::__buffa::oneof::issue_status::Status::NotPlanned(Box::default()),
        IssueStatus::Duplicate { canonical } => {
            v1::__buffa::oneof::issue_status::Status::Duplicate(Box::new(v1::issue_status::Duplicate {
                canonical: canonical.clone(),
            }))
        }
    };
    v1::Issue {
        id: issue.id.clone(),
        number: issue.number,
        revision: issue.revision,
        pinned: issue.pinned,
        author: issue.author.clone(),
        created_at_ms: issue.created_at_ms,
        updated_at_ms: issue.updated_at_ms,
        reopened_at_ms: issue.reopened_at_ms,
        data: v1::IssueData {
            tenant: v1::Assignments::default().into(),
            channel: trogonai_proto::board::v1::ChannelPath {
                value: issue.data.channel.as_str().to_owned(),
            }
            .into(),
            title: issue.data.title.clone(),
            body: issue.data.body.clone(),
            status: v1::IssueStatus { status: Some(status) }.into(),
            assignees: issue.data.assignees.iter().cloned().collect(),
            labels: issue.data.labels.iter().cloned().collect(),
            issue_type: issue.data.issue_type.clone(),
            milestone: issue.data.milestone.clone(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn watcher_records_each_status_once_and_delivers_only_public_status_data() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let store = Store::open(js.clone()).await?;
    let owner = caller("owner");
    store
        .mutate_board(BOARD, &owner, BoardAction::Create { name: "Test".into() })
        .await?;
    let subject = "board.watchers.targets.status";
    let mut sink = js.client().subscribe(subject).await?;
    js.client().flush().await?;
    let filter = EventFilter {
        kinds: ["issue.status_changed".into()].into(),
        ..Default::default()
    };
    store
        .mutate_board(
            BOARD,
            &owner,
            BoardAction::RegisterWatcher(Box::new(Watcher {
                id: "status".into(),
                owner: owner.owner(),
                filter: filter.clone(),
                target: Target::Nats(subject.into()),
            })),
        )
        .await?;
    let mut data = new("dev", "private-issue-title");
    data.body = "private-issue-body".into();
    let created = store.create_issue(BOARD, &owner, data.clone(), Some("create")).await?;
    store.create_issue(BOARD, &owner, data, Some("create")).await?;
    let changes = [
        IssueChange::VerifiedAssignees {
            ids: ["ada".into()].into(),
            workloads: Default::default(),
        },
        IssueChange::VerifiedAssignees {
            ids: ["build".into()].into(),
            workloads: ["build".into()].into(),
        },
        IssueChange::Status(IssueStatus::InReview),
        IssueChange::Status(IssueStatus::InReview),
        IssueChange::Status(IssueStatus::Done),
        IssueChange::Status(IssueStatus::NotPlanned),
        IssueChange::Status(IssueStatus::Backlog),
        IssueChange::Status(IssueStatus::Done),
    ];
    for (index, change) in changes.into_iter().enumerate() {
        let key = format!("change-{index}");
        for _ in 0..2 {
            store
                .update_issue(BOARD, &owner, &created.id, None, vec![change.clone()], Some(&key))
                .await?;
        }
    }
    let expected = [
        (None, 1, "backlog", None, None),
        (Some(1), 2, "planned", None, None),
        (Some(2), 3, "started", None, None),
        (Some(3), 4, "started", None, None),
        (Some(4), 5, "completed", Some("open"), Some(None)),
        (Some(5), 6, "not_planned", None, Some(Some("completed"))),
        (Some(6), 1, "backlog", Some("closed"), Some(Some("not_planned"))),
        (Some(1), 5, "completed", Some("open"), Some(Some("reopened"))),
    ];
    let selected = Feed::new(&store).read(BOARD, &owner.access, None, &filter, 64).await?;
    assert_eq!(selected.len(), expected.len());
    let hidden = Feed::new(&store)
        .read(BOARD, &caller("other").access, None, &filter, 64)
        .await?;
    assert!(hidden.is_empty());
    let watchers = Watchers::open(&store).await?;
    for (event, (from, to, category, previous_state, previous_reason)) in selected.into_iter().zip(expected) {
        let step = watchers.step(
            BOARD,
            "status",
            async |_| Ok(Some(owner.access.clone())),
            1,
            Duration::ZERO,
        );
        assert_eq!(Box::pin(step).await?, DeliveryOutcome::Delivered);
        let received = tokio::time::timeout(Duration::from_secs(3), sink.next())
            .await?
            .unwrap();
        let payload: serde_json::Value = serde_json::from_slice(&received.payload)?;
        assert_eq!(payload["cursor"], event.cursor.0);
        assert_eq!(
            received.headers.unwrap().get("Nats-Msg-Id").unwrap().as_str(),
            delivery_id(BOARD, "status", &event.cursor)?
        );
        assert!(!payload.to_string().contains("private-issue"));
        let body = &payload["event"]["event"];
        assert_eq!(body["current_status"]["id"], 5);
        let change = &body["status_change"];
        assert_eq!(change["from"]["id"].as_u64(), from);
        assert_eq!(change["to"]["id"], to);
        assert_eq!(change["to"]["category"], category);
        assert_eq!(change["previous_state"].as_str(), previous_state);
        assert_eq!(
            change.get("previous_state_reason").map(|r| r["from"].as_str()),
            previous_reason
        );
    }
    Ok(())
}

#[tokio::test]
async fn journal_reconstructs_the_previous_revision_after_restart() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let js = broker.jetstream().await;
    let owner = caller("owner");
    let store = Store::open(js.clone()).await?;
    store
        .mutate_board(BOARD, &owner, BoardAction::Create { name: "History".into() })
        .await?;
    let issue = store.create_issue(BOARD, &owner, new("dev", "Legacy"), None).await?;
    let mut prior = issue;
    for status in [IssueStatus::InProgress, IssueStatus::InReview] {
        let next = prior.apply(&[IssueChange::Status(status)], prior.updated_at_ms + 1)?;
        let event = v1::IssueStatusChanged {
            event: v1::IssueMutation {
                issue: proto_issue(&next).into(),
                actor: owner.actor(),
                ..Default::default()
            }
            .into(),
        };
        let mut headers = async_nats::HeaderMap::new();
        headers.insert("Trogon-Event-Type", "issue.status_changed");
        headers.insert(
            "Nats-Msg-Id",
            trogon_std::NowV7::now_v7(&trogon_std::UuidV7Generator).to_string(),
        );
        js.publish_with_headers(
            format!("trogonai.board.v1.events.{BOARD}.issue.issues"),
            headers,
            event.encode_to_vec().into(),
        )
        .await?
        .await?;
        prior = next;
    }
    drop(store);
    let broker = broker.restart().await;
    let store = Store::open(broker.jetstream().await).await?;
    let events = Feed::new(&store)
        .read(
            BOARD,
            &owner.access,
            None,
            &EventFilter {
                kinds: ["issue.status_changed".into()].into(),
                ..Default::default()
            },
            32,
        )
        .await?;
    let transitions: Vec<_> = events
        .into_iter()
        .map(|e| {
            let FeedPayload::Issue {
                status_change: Some(change),
                current_status: Some(now),
                ..
            } = e.event
            else {
                panic!("missing captured status")
            };
            (change.from.map(|s| s.id), change.to.id, now.id)
        })
        .collect();
    assert_eq!(transitions, [(None, 1, 4), (Some(1), 3, 4), (Some(3), 4, 4)]);
    Ok(())
}
