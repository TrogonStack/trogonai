use super::{Gateway, Store, TestAuthority, api, common};
use anyhow::Result;
use board_domain::filter::EventFilter;
use board_server::auth::Authority;
use connectrpc::{ErrorCode, Protocol};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::sync::Arc;
use ulid::Ulid;

fn read<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

#[tokio::test]
async fn editable_clones_match_catalogs_and_recheck_both_boards_and_source_revision() -> Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    });
    let store = Store::open(broker.jetstream().await).await?;
    let gateway = Gateway {
        store: store.clone(),
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, gateway.router()).await });
    let owner = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    let observer = board_client::connect(&endpoint, Protocol::Grpc, Some(&auth.observer), None)?;
    let board = || format!("brd_{}", Ulid::generate().to_string().to_lowercase());
    let from = board();
    let to = board();
    let grant = |b: &str, permissions: &[&str]| {
        read::<api::MutateBoardRequest>(
            json!({"boardId":b,"grant":{"id":"triage","pattern":"*","grantee":{"person":"observer"},"permissions":permissions}}),
        )
    };
    for b in [&from, &to] {
        owner
            .mutate_board(read(json!({"boardId":b,"createName":"Engineering"})))
            .await?;
        owner
            .save_issue_metadata(read(
                json!({"boardId":b,"id":"shared","entry":{"name":"Defect","label":{"color":"990000"}}}),
            ))
            .await?;
        owner.save_issue_metadata(read(json!({"boardId":b,"id":"release","entry":{"name":"Release","milestone":{"dueOn":if b==&from {"2026-12-10"}else{"2026-12-11"}}}}))).await?;
    }
    owner
        .save_issue_metadata(read(
            json!({"boardId":from,"id":"only","entry":{"name":"Source only","label":{"color":"aaaaaa"}}}),
        ))
        .await?;
    owner
        .mutate_board(grant(&from, &["PERMISSION_READ", "PERMISSION_LABEL"]))
        .await?;
    let source = owner.create_issue(read(json!({"boardId":from,"channel":"eng","title":"Source","body":"Coordinate with @observer","labels":["Defect","Source only"],"milestone":"Release","assignees":["observer"],"status":"ISSUE_STATUS_IN_REVIEW"}))).await?.into_owned();
    owner
        .write_message(read(
            json!({"boardId":from,"threadId":source.thread_id,"reply":{"content":{"markdown":"Source discussion"}}}),
        ))
        .await?;
    let prepare = |destination: &str| {
        read::<api::PrepareIssueCloneRequest>(
            json!({"boardId":from,"issueId":source.id,"destinationBoardId":destination}),
        )
    };
    let local = owner
        .prepare_issue_clone(prepare(&from))
        .await?
        .into_owned()
        .draft
        .into_option()
        .unwrap();
    assert_eq!(local.labels, source.labels);
    assert_eq!(local.milestone, source.milestone);
    assert_eq!(local.assignees, source.assignees);
    assert_eq!(
        observer.prepare_issue_clone(prepare(&to)).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    let mut proposal = owner.prepare_issue_clone(prepare(&to)).await?.into_owned();
    let mut draft = proposal.draft.into_option().unwrap();
    assert_eq!(draft.labels, ["Defect"]);
    assert!(draft.milestone.is_none());
    assert!(draft.assignees.is_empty());
    assert_eq!(draft.title, source.title);
    draft.title = "Edited before creation".into();
    draft.idempotency_key = Some("copy-once".into());
    proposal.draft = Some(draft.clone()).into();
    assert_eq!(
        observer.clone_issue(proposal.clone()).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    owner
        .mutate_board(grant(&to, &["PERMISSION_READ", "PERMISSION_POST"]))
        .await?;
    assert_eq!(
        observer.prepare_issue_clone(prepare(&to)).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );
    let mut invalid = proposal.clone();
    let mut edited = draft.clone();
    edited.assignees.push("nobody".into());
    invalid.draft = Some(edited).into();
    assert_eq!(
        owner.clone_issue(invalid).await.unwrap_err().code,
        ErrorCode::InvalidArgument
    );
    let (a, b) = tokio::join!(owner.clone_issue(proposal.clone()), owner.clone_issue(proposal.clone()));
    let copy = a?.into_owned();
    assert_eq!(copy, b?.into_owned());
    let mut conflicting = proposal.clone();
    let mut changed = draft.clone();
    changed.title = "Different clone".into();
    conflicting.draft = Some(changed).into();
    assert_eq!(
        owner.clone_issue(conflicting).await.unwrap_err().code,
        ErrorCode::AlreadyExists
    );
    assert_ne!(copy.id, source.id);
    assert_eq!(copy.title, "Edited before creation");
    assert_eq!(copy.revision, 1);
    assert_eq!(copy.status.as_known(), Some(api::IssueStatus::Backlog));
    assert_eq!(copy.body, "Coordinate with @observer");
    let lookup = |b: &str, id: &str| read::<api::GetIssueRequest>(json!({"boardId":b,"issueId":id}));
    assert_eq!(owner.get_issue(lookup(&from, &source.id)).await?.into_owned(), source);
    let thread = owner
        .get_thread(read(json!({"boardId":to,"threadId":copy.thread_id})))
        .await?
        .into_owned();
    assert_eq!(thread.messages.len(), 1);
    let caller = auth.caller(&store, &to, &auth.owner, None).await?;
    let filter = EventFilter {
        mention: Some("observer".into()),
        ..Default::default()
    };
    let projected = store.get_issue(&to, &caller, &copy.id).await?;
    assert!(!filter.matches_issue("issue.created", &projected, "owner"));
    let inbox = || read::<api::DiscoverIssuesRequest>(json!({"inbox":"ISSUE_INBOX_SCOPE_MENTIONED"}));
    let ids = observer.discover_issues(inbox()).await?.into_owned().issues;
    assert!(ids.iter().any(|i| i.issue.id == source.id));
    assert!(!ids.iter().any(|i| i.issue.id == copy.id));
    let patch = |b: &str, id: &str, body: &str| {
        read::<api::UpdateIssueRequest>(json!({"boardId":b,"issueId":id,"patch":{"body":body}}))
    };
    owner.update_issue(patch(&to, &copy.id, "No mentions")).await?;
    owner
        .update_issue(patch(&to, &copy.id, "Fresh mention @observer"))
        .await?;
    assert!(
        observer
            .discover_issues(inbox())
            .await?
            .into_owned()
            .issues
            .iter()
            .any(|i| i.issue.id == copy.id)
    );
    owner.update_issue(patch(&from, &source.id, "Updated source")).await?;
    assert_eq!(owner.clone_issue(proposal.clone()).await?.into_owned(), copy);
    let mut assigned = owner.prepare_issue_clone(prepare(&to)).await?.into_owned();
    let mut assigned_draft = assigned.draft.into_option().unwrap();
    assert_eq!(assigned_draft.assignees, ["observer"]);
    assigned_draft.idempotency_key = Some("clone-assigned".into());
    assigned.draft = Some(assigned_draft).into();
    let assigned_copy = owner.clone_issue(assigned.clone()).await?.into_owned();
    assert_eq!(assigned_copy.status.as_known(), Some(api::IssueStatus::Todo));
    owner
        .mutate_board(read(json!({"boardId":to,"revokeGrantId":"triage"})))
        .await?;
    assert_eq!(owner.clone_issue(assigned).await?.into_owned(), assigned_copy);
    let mut stale = proposal.clone();
    draft.idempotency_key = Some("fresh-key".into());
    stale.draft = Some(draft).into();
    assert_eq!(owner.clone_issue(stale).await.unwrap_err().code, ErrorCode::Aborted);
    owner
        .close_issue(read(
            json!({"boardId":from,"issueId":source.id,"reason":"ISSUE_CLOSE_REASON_COMPLETED"}),
        ))
        .await?;
    assert_eq!(
        owner.prepare_issue_clone(prepare(&from)).await.unwrap_err().code,
        ErrorCode::FailedPrecondition
    );
    assert_eq!(owner.clone_issue(proposal).await?.into_owned(), copy);
    server.abort();
    Ok(())
}
