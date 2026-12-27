use super::*;
use anyhow::Context;
use serde_json::json;

#[tokio::test]
async fn triage_api_routes_deduplicates_decides_and_filters_by_access() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    });
    let store = Store::open(broker.jetstream().await).await?;
    let handler = Arc::new(Gateway {
        store,
        auth: auth.clone(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, handler.router()).await });
    let client = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    let observer = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.observer), None)?;
    let board = format!("brd_{}", Ulid::generate().to_string().to_ascii_lowercase());
    client
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName("Engineering".into())),
            ..Default::default()
        })
        .await
        .context("create board")?;
    let form: api::IssueFormDefinition = serde_json::from_value(json!({
        "id": "intake",
        "name": "Intake",
        "channel": "eng",
        "defaultTitle": "Incoming report",
        "labels": ["Billing"],
        "elements": [],
        "triage": {
            "enabled": true,
            "rules": [{"id": "billing", "label": "Billing", "reviewer": "owner"}]
        }
    }))?;
    client
        .save_issue_form(api::SaveIssueFormRequest {
            board_id: board.clone(),
            id: "intake".into(),
            if_revision: 0,
            form: form.into(),
            ..Default::default()
        })
        .await
        .context("save form")?;
    client
        .mutate_board(serde_json::from_value(json!({
            "boardId": board,
            "grant": {
                "id": "reviewer",
                "pattern": "*",
                "grantee": {"person": "observer"},
                "permissions": ["PERMISSION_READ", "PERMISSION_LABEL"]
            }
        }))?)
        .await
        .context("grant reviewer")?;
    let submit: api::SubmitIssueFormRequest = serde_json::from_value(json!({
        "boardId": board,
        "id": "intake",
        "formRevision": 1,
        "title": "Duplicate invoice",
        "answers": {},
        "idempotencyKey": "submission"
    }))?;
    let first = client
        .submit_issue_form(submit.clone())
        .await
        .context("first submit")?
        .into_owned();
    let replay = client
        .submit_issue_form(submit)
        .await
        .context("replay submit")?
        .into_owned();
    assert_eq!(first, replay);
    let entry = first.triage_entry.as_option().unwrap().clone();
    assert_eq!(entry.issue_id, first.id);
    assert_eq!(entry.revision, 1);
    assert_eq!(entry.rule_id, "billing");
    assert_eq!(entry.reviewer, "owner");
    assert_eq!(entry.state, "pending");

    let list: api::ListIssueTriageRequest = serde_json::from_value(json!({
        "boardId": board,
        "view": "active"
    }))?;
    let active = client
        .list_issue_triage(list.clone())
        .await
        .context("owner list")?
        .into_owned()
        .entries;
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].id, entry.id);
    let observer_active = observer
        .list_issue_triage(list)
        .await
        .context("observer list")?
        .into_owned()
        .entries;
    assert_eq!(observer_active.len(), 1);
    let outsider = board_client::connect(&endpoint, Protocol::Connect, None, None)?;
    let outsider_list: api::ListIssueTriageRequest = serde_json::from_value(json!({
        "boardId": board,
        "view": "all"
    }))?;
    assert_eq!(
        outsider.list_issue_triage(outsider_list).await.unwrap_err().code,
        ErrorCode::Unauthenticated
    );

    let accepted: api::IssueTriageDecisionResult = client
        .accept_issue_triage(serde_json::from_value(json!({
            "boardId": board,
            "entryId": entry.id,
            "ifRevision": entry.revision,
            "classification": "Bug",
            "assignee": "owner",
            "idempotencyKey": "accept"
        }))?)
        .await
        .context("accept")?
        .into_owned();
    assert!(accepted.applied);
    let decision = accepted.decision.as_option().unwrap();
    assert_eq!(decision.outcome, "accepted");
    assert_eq!(decision.classification, "Bug");
    assert_eq!(decision.assignee, "owner");
    let issue = client
        .get_issue(api::GetIssueRequest {
            board_id: board.clone(),
            issue_id: first.id.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(issue.issue_type.as_deref(), Some("Bug"));
    assert_eq!(issue.assignees, vec!["owner".to_owned()]);
    assert_eq!(issue.status.as_known(), Some(api::IssueStatus::Todo));
    let all: api::ListIssueTriageRequest = serde_json::from_value(json!({
        "boardId": board,
        "view": "all"
    }))?;
    let decided = client.list_issue_triage(all).await?.into_owned().entries;
    assert_eq!(decided.len(), 1);
    assert_eq!(decided[0].state, "accepted");
    assert!(
        client
            .list_issue_triage(serde_json::from_value(json!({"boardId": board, "view": "active"}))?,)
            .await?
            .into_owned()
            .entries
            .is_empty()
    );
    assert!(
        observer
            .get_issue_triage(api::GetIssueTriageRequest {
                board_id: board.clone(),
                issue_id: first.id.clone(),
                ..Default::default()
            })
            .await
            .is_ok()
    );

    let second = client
        .submit_issue_form(serde_json::from_value(json!({
            "boardId": board,
            "id": "intake",
            "formRevision": 1,
            "title": "Second report",
            "answers": {},
            "idempotencyKey": "second"
        }))?)
        .await?
        .into_owned();
    let second_entry = second.triage_entry.as_option().unwrap();
    let before = second.status;
    let declined: api::IssueTriageDecisionResult = client
        .decline_issue_triage(serde_json::from_value(json!({
            "boardId": board,
            "entryId": second_entry.id,
            "ifRevision": second_entry.revision,
            "reason": "Not actionable",
            "idempotencyKey": "decline"
        }))?)
        .await?
        .into_owned();
    assert!(declined.applied);
    assert_eq!(declined.decision.as_option().unwrap().reason, "Not actionable");
    let after = client
        .get_issue(api::GetIssueRequest {
            board_id: board.clone(),
            issue_id: second.id.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(after.status, before);

    let third = client
        .submit_issue_form(serde_json::from_value(json!({
            "boardId": board,
            "id": "intake",
            "formRevision": 1,
            "title": "Reassign me",
            "answers": {},
            "idempotencyKey": "third"
        }))?)
        .await?
        .into_owned();
    let third_entry = third.triage_entry.as_option().unwrap();
    let reassigned = client
        .reassign_issue_triage(serde_json::from_value(json!({
            "boardId": board,
            "entryId": third_entry.id,
            "ifRevision": third_entry.revision,
            "reviewer": "observer"
        }))?)
        .await?
        .into_owned();
    assert_eq!(reassigned.reviewer, "observer");
    assert_eq!(reassigned.revision, third_entry.revision + 1);
    let taken = observer
        .take_issue_triage(serde_json::from_value(json!({
            "boardId": board,
            "entryId": third_entry.id,
            "ifRevision": reassigned.revision
        }))?)
        .await?
        .into_owned();
    assert_eq!(taken.reviewer, "observer");

    let duplicate = client
        .submit_issue_form(serde_json::from_value(json!({
            "boardId": board,
            "id": "intake",
            "formRevision": 1,
            "title": "Duplicate me",
            "answers": {},
            "idempotencyKey": "duplicate"
        }))?)
        .await?
        .into_owned();
    let duplicate_entry = duplicate.triage_entry.as_option().unwrap();
    let marked = client
        .duplicate_issue_triage(serde_json::from_value(json!({
            "boardId": board,
            "entryId": duplicate_entry.id,
            "ifRevision": duplicate_entry.revision,
            "target": first.id,
            "idempotencyKey": "duplicate-decision"
        }))?)
        .await?
        .into_owned();
    assert!(marked.applied);
    assert_eq!(marked.decision.as_option().unwrap().outcome, "duplicate");
    let duplicate_issue = client
        .get_issue(api::GetIssueRequest {
            board_id: board.clone(),
            issue_id: duplicate.id.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(
        duplicate_issue.duplicate_of_issue_id.as_deref(),
        Some(first.id.as_str())
    );
    server.abort();
    Ok(())
}

#[tokio::test]
async fn triage_review_requests_reach_the_authenticated_inbox_and_retract() -> anyhow::Result<()> {
    let broker = common::Server::start_restartable().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    });
    let store = Store::open(broker.jetstream().await).await?;
    let handler = Arc::new(Gateway {
        store,
        auth: auth.clone(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, handler.router()).await });
    let owner = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    let reviewer = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.observer), None)?;
    let board = format!("brd_{}", Ulid::generate().to_string().to_ascii_lowercase());
    owner
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName("Engineering".into())),
            ..Default::default()
        })
        .await?;
    let form: api::IssueFormDefinition = serde_json::from_value(json!({
        "id": "intake",
        "name": "Private intake",
        "channel": "eng",
        "defaultTitle": "Private report",
        "labels": ["Billing"],
        "elements": [],
        "triage": {
            "enabled": true,
            "rules": [{"id": "billing", "label": "Billing", "reviewer": "observer"}]
        }
    }))?;
    owner
        .save_issue_form(api::SaveIssueFormRequest {
            board_id: board.clone(),
            id: "intake".into(),
            if_revision: 0,
            form: form.into(),
            ..Default::default()
        })
        .await?;
    owner
        .mutate_board(serde_json::from_value(json!({
            "boardId": board,
            "grant": {
                "id": "reviewer",
                "pattern": "*",
                "grantee": {"person": "observer"},
                "permissions": ["PERMISSION_READ", "PERMISSION_LABEL"]
            }
        }))?)
        .await?;

    let submit: api::SubmitIssueFormRequest = serde_json::from_value(json!({
        "boardId": board,
        "id": "intake",
        "formRevision": 1,
        "title": "Duplicate invoice",
        "answers": {},
        "idempotencyKey": "private-submission"
    }))?;
    let first = owner.submit_issue_form(submit.clone()).await?.into_owned();
    let replay = owner.submit_issue_form(submit).await?.into_owned();
    assert_eq!(first, replay);
    let entry = first.triage_entry.as_option().unwrap().clone();

    let inbox = reviewer
        .read_inbox(api::ReadInboxRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(inbox.unread_count, 1);
    assert_eq!(inbox.items.len(), 1);
    assert_eq!(inbox.items[0].reasons.len(), 1);
    assert_eq!(inbox.items[0].reasons[0].kind, "review_request");
    assert_eq!(inbox.items[0].reasons[0].source_id, format!("triage:{}", entry.id));
    assert_eq!(inbox.items[0].reasons[0].actor, "owner");

    let acknowledged = reviewer
        .acknowledge_inbox(api::MarkInboxReadRequest {
            board_id: board.clone(),
            target: Some(api::mark_inbox_read_request::Target::IssueId(first.id.clone())),
            through_revision: Some(inbox.items[0].revision),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(acknowledged.unread_count, 0);

    let reassigned = owner
        .reassign_issue_triage(serde_json::from_value(json!({
            "boardId": board,
            "entryId": entry.id,
            "ifRevision": entry.revision,
            "reviewer": "owner"
        }))?)
        .await?
        .into_owned();
    assert_eq!(reassigned.reviewer, "owner");
    let reviewer_inbox = reviewer
        .read_inbox(api::ReadInboxRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(reviewer_inbox.unread_count, 0);
    let owner_inbox = owner
        .read_inbox(api::ReadInboxRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(owner_inbox.unread_count, 1);

    let returned = owner
        .reassign_issue_triage(serde_json::from_value(json!({
            "boardId": board,
            "entryId": entry.id,
            "ifRevision": reassigned.revision,
            "reviewer": "observer"
        }))?)
        .await?
        .into_owned();
    assert!(returned.revision > reassigned.revision);
    let reviewer_inbox = reviewer
        .read_inbox(api::ReadInboxRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(reviewer_inbox.unread_count, 1);
    assert!(reviewer_inbox.items[0].revision > acknowledged.items[0].revision);

    let accepted = reviewer
        .accept_issue_triage(serde_json::from_value(json!({
            "boardId": board,
            "entryId": entry.id,
            "ifRevision": returned.revision,
            "classification": "Bug",
            "assignee": "owner",
            "idempotencyKey": "private-accept"
        }))?)
        .await?
        .into_owned();
    assert!(accepted.applied);
    let reviewer_inbox = reviewer
        .read_inbox(api::ReadInboxRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(reviewer_inbox.unread_count, 0);
    assert!(reviewer_inbox.items.is_empty());

    owner
        .mutate_board(serde_json::from_value(json!({
            "boardId": board,
            "revokeGrantId": "reviewer"
        }))?)
        .await?;
    let reviewer_inbox = reviewer
        .read_inbox(api::ReadInboxRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(reviewer_inbox.unread_count, 0);
    assert!(reviewer_inbox.items.is_empty());
    assert!(!serde_json::to_string(&reviewer_inbox)?.contains("Duplicate invoice"));
    server.abort();
    Ok(())
}
