use super::{Gateway, Store, TestAuthority, api, common};
use anyhow::Result;
use connectrpc::Protocol;
use serde_json::{Value, json};
use std::sync::Arc;
use ulid::Ulid;

#[tokio::test]
async fn discovery_inboxes_and_typed_workload_handoff() -> Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    });
    let gateway = Gateway {
        store: Store::open(broker.jetstream().await).await?,
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, gateway.router()).await });
    let owner = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    let reader = board_client::connect(&endpoint, Protocol::Grpc, Some(&auth.observer), None)?;
    let machine_credential = auth.machine_credential();
    let machine = board_client::connect(&endpoint, Protocol::Grpc, Some(&machine_credential), None)?;
    let http = reqwest::Client::new();
    let mut boards = Vec::new();
    for name in ["Visible", "Hidden"] {
        let b = format!("brd_{}", Ulid::generate().to_string().to_lowercase());
        owner
            .mutate_board(serde_json::from_value(json!({"boardId":b,"createName":name}))?)
            .await?;
        owner
            .create_issue(serde_json::from_value(
                json!({"boardId":b,"channel":"work","title":"Retry","body":"Paging @observer","labels":["bug"]}),
            )?)
            .await?;
        boards.push(b);
    }
    let b = &boards[0];
    for (kind, id) in [("person", "observer"), ("workload", "machine")] {
        owner.mutate_board(serde_json::from_value(json!({"boardId":b,"grant":{"id":id,"pattern":"*","grantee":{(kind):id},"permissions":["PERMISSION_READ","PERMISSION_POST"]}}))?).await?;
    }
    let issue = |id: &str, enqueue: bool| {
        serde_json::from_value::<api::AssignIssueRequest>(
            json!({"boardId":b,"issueId":"1","principalId":id,"enqueue":enqueue,"idempotencyKey":format!("assign-{id}-{enqueue}")}),
        )
    };
    let directory = reader
        .list_issue_assignees(serde_json::from_value(json!({"boardId":b,"channel":"work"}))?)
        .await?
        .into_owned();
    assert_eq!(directory.assignees.len(), 3);
    assert!(
        directory
            .assignees
            .iter()
            .any(|p| p.principal_id == "machine" && p.kind.as_known() == Some(api::IssueAssigneeKind::Workload))
    );
    assert_eq!(
        owner.assign_issue(issue("unknown", false)?).await.unwrap_err().code,
        connectrpc::ErrorCode::InvalidArgument
    );
    let person = owner.assign_issue(issue("observer", false)?).await?.into_owned();
    assert_eq!(person.status.as_known(), Some(api::IssueStatus::Todo));
    assert_eq!(
        owner.assign_issue(issue("observer", true)?).await.unwrap_err().code,
        connectrpc::ErrorCode::InvalidArgument
    );
    let search = |inbox: api::IssueInboxScope, token: Option<String>| api::DiscoverIssuesRequest {
        query: "label:bug sort:created-asc".into(),
        inbox: inbox.into(),
        page_size: 1,
        page_token: token,
        ..Default::default()
    };
    for inbox in [
        api::IssueInboxScope::All,
        api::IssueInboxScope::Assigned,
        api::IssueInboxScope::Mentioned,
    ] {
        let found = reader.discover_issues(search(inbox, None)).await?.into_owned();
        assert_eq!(found.issues.len(), 1);
        assert_eq!(&found.issues[0].board_id, b);
        assert!(found.next_page_token.is_none());
    }
    let first = owner
        .discover_issues(search(api::IssueInboxScope::Created, None))
        .await?
        .into_owned();
    let second = owner
        .discover_issues(search(api::IssueInboxScope::Created, first.next_page_token.clone()))
        .await?
        .into_owned();
    assert_ne!(first.issues[0].board_id, second.issues[0].board_id);
    assert_eq!(
        reader
            .discover_issues(search(api::IssueInboxScope::Created, first.next_page_token))
            .await
            .unwrap_err()
            .code,
        connectrpc::ErrorCode::InvalidArgument
    );
    reader
        .set_issue_subscription(serde_json::from_value(
            json!({"boardId":b,"issueId":"1","subscribed":true}),
        )?)
        .await?;
    assert_eq!(
        reader
            .discover_issues(search(api::IssueInboxScope::Subscribed, None))
            .await?
            .into_owned()
            .issues
            .len(),
        1
    );
    let no_task = || api::ClaimNextRequest {
        board_id: b.clone(),
        channel: "work".into(),
        lease_ms: 30000,
        ..Default::default()
    };
    let assigned = owner.assign_issue(issue("machine", false)?).await?.into_owned();
    assert_eq!(assigned.status.as_known(), Some(api::IssueStatus::InProgress));
    assert!(
        machine
            .claim_next(no_task())
            .await?
            .into_owned()
            .claimed
            .as_option()
            .is_none()
    );
    let handed = owner.assign_issue(issue("machine", true)?).await?.into_owned();
    assert_eq!(handed, owner.assign_issue(issue("machine", true)?).await?.into_owned());
    assert!(
        owner
            .claim_next(no_task())
            .await?
            .into_owned()
            .claimed
            .as_option()
            .is_none()
    );
    let claimed = machine.claim_next(no_task()).await?.into_owned();
    let receipt = claimed.claimed.as_option().unwrap();
    assert_eq!(receipt.thread_id, handed.thread_id);
    assert!(receipt.task_id.as_deref().unwrap().starts_with("tsk_"));
    let url = format!("{endpoint}/v1alpha1/issues:search");
    let discovered: Value = http
        .post(&url)
        .bearer_auth(&auth.owner)
        .json(&json!({"inbox":"ISSUE_INBOX_SCOPE_ALL","query":"label:bug"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(discovered["issues"].as_array().unwrap().len(), 2);
    let view_url = format!("{endpoint}/v1alpha1/dashboard/views/reported");
    let view: Value = http
        .put(&view_url)
        .bearer_auth(&auth.owner)
        .json(&json!({"name":"Reported bugs","layout":"list","inbox":"ISSUE_INBOX_SCOPE_CREATED","query":"label:bug"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(view["inbox"], "ISSUE_INBOX_SCOPE_CREATED");
    assert_eq!(view["scope"], "personal");
    assert!(
        reader
            .list_issue_views(api::ListIssueViewsRequest::default())
            .await?
            .into_owned()
            .views
            .is_empty()
    );
    assert!(
        !http
            .delete(format!("{view_url}?ifRevision=0"))
            .bearer_auth(&auth.owner)
            .send()
            .await?
            .status()
            .is_success()
    );
    assert!(
        http.delete(format!("{view_url}?ifRevision={}", view["revision"].as_str().unwrap()))
            .bearer_auth(&auth.owner)
            .send()
            .await?
            .status()
            .is_success()
    );
    owner
        .mutate_board(serde_json::from_value(json!({"boardId":b,"revokeGrantId":"observer"}))?)
        .await?;
    assert!(
        reader
            .discover_issues(search(api::IssueInboxScope::Subscribed, None))
            .await?
            .into_owned()
            .issues
            .is_empty()
    );
    server.abort();
    Ok(())
}
