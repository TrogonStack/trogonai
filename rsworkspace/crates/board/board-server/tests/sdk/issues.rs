use super::{Gateway, Store, TestAuthority, api, common};
use board_domain::board::{BoardAction, ChannelPattern, Grant, Grantee, Permission};
use board_server::auth::Authority;
use connectrpc::{ErrorCode, Protocol};
use serde_json::{Value, json};
use std::sync::Arc;
use ulid::Ulid;

#[tokio::test]
async fn issue_workflow_through_connect_grpc_and_rest() -> anyhow::Result<()> {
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
    let board = format!("brd_{}", Ulid::generate().to_string().to_lowercase());
    owner
        .mutate_board(api::MutateBoardRequest {
            board_id: board.clone(),
            action: Some(api::mutate_board_request::Action::CreateName("Issues".into())),
            ..Default::default()
        })
        .await?;
    let base = format!("{endpoint}/v1alpha1/boards/{board}/issues");
    let http = reqwest::Client::new();
    let request = json!({"channel":"triage","title":"Investigate cold starts","body":"The initial handshake times out.","labels":["network","bug"],"assignees":["owner"],"issueType":"Bug","milestone":"v2","fields":{"Priority":{"singleSelect":"High"}}});
    let create = || {
        http.post(&base)
            .bearer_auth(&auth.owner)
            .header("Idempotency-Key", "initial")
            .json(&request)
    };
    let first: Value = create().send().await?.error_for_status()?.json().await?;
    let replay: Value = create().send().await?.error_for_status()?.json().await?;
    assert_eq!(first, replay);
    assert_eq!(first["number"], "1");
    assert_eq!(first["state"], "ISSUE_STATE_OPEN");
    let id = first["id"].as_str().unwrap();
    let thread = first["threadId"].as_str().unwrap();
    assert!(id.starts_with("iss_"));
    assert!(thread.starts_with("thr_"));
    assert_eq!(
        owner
            .get_issue(api::GetIssueRequest {
                board_id: board.clone(),
                issue_id: thread.into(),
                ..Default::default()
            })
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    assert_eq!(
        owner
            .get_thread(api::GetThreadRequest {
                board_id: board.clone(),
                thread_id: id.into(),
                ..Default::default()
            })
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidArgument
    );
    let other = owner
        .create_issue(api::CreateIssueRequest {
            board_id: board.clone(),
            channel: "triage".into(),
            title: "Fix handshake retry".into(),
            status: api::IssueStatus::InProgress.into(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(other.number, 2);
    let active: Value = http
        .post(format!("{base}:search"))
        .bearer_auth(&auth.owner)
        .json(&json!({"query":"(category:planned OR category:started)"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(active["issues"].as_array().unwrap().len(), 2);
    let read = api::GetIssueRequest {
        board_id: board.clone(),
        issue_id: "1".into(),
        ..Default::default()
    };
    assert_eq!(owner.get_issue(read.clone()).await?.into_owned().id, id);
    assert_eq!(reader.get_issue(read).await.unwrap_err().code, ErrorCode::NotFound);
    let anonymous = board_client::connect(&endpoint, Protocol::Connect, None, None)?;
    assert_eq!(
        anonymous
            .list_issues(api::ListIssuesRequest {
                board_id: board.clone(),
                ..Default::default()
            })
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unauthenticated
    );
    let hidden = reader
        .get_repository_board(api::GetRepositoryBoardRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert!(hidden.columns.iter().all(|c| c.total == 0 && c.issues.is_empty()));

    let patch = json!({"ifRevision":"1","patch":{"status":"ISSUE_STATUS_IN_REVIEW","labels":{"values":["bug"]},"body":"","clearMilestone":{},"fields":{"Estimate":{"number":3}}}});
    let update = || http.patch(format!("{base}/1")).bearer_auth(&auth.owner).json(&patch);
    let edited: Value = update().send().await?.error_for_status()?.json().await?;
    assert_eq!(edited["status"], "ISSUE_STATUS_IN_REVIEW");
    assert_eq!(edited["revision"], "2");
    assert!(edited.get("milestone").is_none());
    assert_eq!(edited["labels"], json!(["bug"]));
    assert_eq!(update().send().await?.json::<Value>().await?["code"], "aborted");

    let search:Value=http.post(format!("{base}:search")).bearer_auth(&auth.owner)
        .json(&json!({"query":"is:open label:bug \"cold starts\" -assignee:other","filter":{"fields":{"Priority":{"singleSelect":"High"}}}}))
        .send().await?.error_for_status()?.json().await?;
    assert_eq!(search["issues"][0]["id"], id);
    assert_eq!(search["issues"].as_array().unwrap().len(), 1);
    let page: Value = http
        .get(&base)
        .query(&[("state", "all"), ("pageSize", "1")])
        .bearer_auth(&auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(page["issues"][0]["id"], other.id);
    let cursor = page["nextPageToken"].as_str().unwrap();
    let next = owner
        .list_issues(api::ListIssuesRequest {
            board_id: board.clone(),
            state: Some("all".into()),
            page_size: 1,
            page_token: Some(cursor.into()),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(next.issues[0].id, id);
    assert!(next.next_page_token.is_none());
    let mismatched = owner
        .list_issues(api::ListIssuesRequest {
            board_id: board.clone(),
            label: Some("bug".into()),
            page_token: Some(cursor.into()),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(mismatched.code, ErrorCode::InvalidArgument);
    for action in [
        json!({"setParent":{"parentIssueId":"1"}}),
        json!({"addBlockedBy":{"blockerIssueId":"1"}}),
        json!({"addRelated":{"issueId":"1"}}),
    ] {
        http.post(format!("{base}/2/relationships:change"))
            .bearer_auth(&auth.owner)
            .json(&action)
            .send()
            .await?
            .error_for_status()?;
    }
    let closed = owner
        .close_issue(api::CloseIssueRequest {
            board_id: board.clone(),
            issue_id: "2".into(),
            reason: api::IssueCloseReason::Duplicate.into(),
            duplicate_of_issue_id: Some("1".into()),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(closed.duplicate_of_issue_id.as_deref(), Some(id));
    assert_eq!(closed.state_reason.as_deref(), Some("duplicate"));
    let active = owner
        .search_issues(serde_json::from_value(json!({
            "boardId":board,"query":"(category:planned OR category:started)"
        }))?)
        .await?
        .into_owned();
    assert_eq!(active.issues.len(), 1);
    assert_eq!(active.issues[0].id, id);
    let transitions = owner
        .read_events(serde_json::from_value(json!({
            "boardId":board,"filter":{"threadId":other.thread_id,"kinds":["issue.status_changed"]}
        }))?)
        .await?
        .into_owned()
        .events;
    assert_eq!(transitions.len(), 2);
    let first = transitions[0].issue_status_change.as_option().unwrap();
    assert!(first.from.as_option().is_none());
    let created = first.to.as_option().unwrap();
    assert_eq!(
        (created.id, created.name.as_str(), created.category.as_str()),
        (3, "In progress", "started")
    );
    assert_eq!(transitions[0].current_issue_status.as_option().unwrap().id, 7);
    let close = transitions[1].issue_status_change.as_option().unwrap();
    assert_eq!(close.from.as_option().unwrap().id, 3);
    assert_eq!(close.to.as_option().unwrap().id, 7);
    assert_eq!(close.previous_state.as_deref(), Some("open"));
    assert!(close.previous_state_reason.as_option().unwrap().from.is_none());
    let replay = owner
        .get_board_event(api::GetBoardEventRequest {
            board_id: board.clone(),
            cursor: transitions[0].cursor.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(replay.issue_status_change, transitions[0].issue_status_change);
    let related = owner
        .get_issue_relationships(api::GetIssueRelationshipsRequest {
            board_id: board.clone(),
            issue_id: "1".into(),
            ..Default::default()
        })
        .await?
        .into_owned();
    for edges in [
        &related.child_issue_ids,
        &related.blocks_issue_ids,
        &related.duplicate_issue_ids,
        &related.related_issue_ids,
    ] {
        assert_eq!(edges.as_slice(), std::slice::from_ref(&other.id));
    }
    assert_eq!(related.progress.as_option().unwrap().percent_completed, 100);
    let default_page = owner
        .list_issues(api::ListIssuesRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(default_page.issues.len(), 1);
    let board_view = owner
        .get_repository_board(api::GetRepositoryBoardRequest {
            board_id: board.clone(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(board_view.columns.iter().map(|c| c.total).sum::<u64>(), 2);
    assert!(
        board_view
            .columns
            .iter()
            .any(|c| c.status == api::IssueStatus::Duplicate && c.issues[0].id == other.id)
    );
    http.patch(format!("{base}/1"))
        .bearer_auth(&auth.owner)
        .json(&json!({"patch":{"pinned":true}}))
        .send()
        .await?
        .error_for_status()?;
    let pinned = owner
        .search_issues(api::SearchIssuesRequest {
            board_id: board.clone(),
            query: "is:pinned sort:created-asc".into(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(pinned.issues.len(), 1);
    assert!(pinned.issues[0].pinned);
    assert_eq!(pinned.issues[0].id, id);
    let reopened = owner
        .reopen_issue(api::ReopenIssueRequest {
            board_id: board.clone(),
            issue_id: other.id,
            status: api::IssueStatus::Todo.into(),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(reopened.state, api::IssueState::Open);
    assert!(reopened.duplicate_of_issue_id.is_none());
    assert_eq!(reopened.state_reason.as_deref(), Some("reopened"));
    Box::pin(collaboration_workflow(
        &http,
        &endpoint,
        &auth.owner,
        &auth.observer,
        &board,
        thread,
    ))
    .await?;
    server.abort();
    Ok(())
}

async fn collaboration_workflow(
    http: &reqwest::Client,
    base: &str,
    owner: &str,
    reader: &str,
    board: &str,
    thread: &str,
) -> anyhow::Result<()> {
    let mutate = format!("{}/v1alpha1/boards/{board}:mutate", base);
    let api = format!("{base}/v1alpha1/boards/{board}/issues/1");
    let client = |verb, path: &str, token: &str| http.request(verb, format!("{api}/{path}")).bearer_auth(token);
    let subscribe = |token: &str, subscribed| {
        client(reqwest::Method::PUT, "subscription", token).json(&json!({"subscribed":subscribed}))
    };
    assert!(!subscribe(reader, true).send().await?.status().is_success());
    http.post(&mutate).bearer_auth(owner).json(&json!({"grant":{"id":"participant","pattern":"*","grantee":{"person":"observer"},"permissions":["PERMISSION_READ","PERMISSION_POST"]}})).send().await?.error_for_status()?;
    assert_eq!(
        subscribe(reader, true)
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?["subscribed"],
        true
    );
    let notify = || client(reqwest::Method::GET, "notifications", reader);
    let initial = notify().send().await?.error_for_status()?.json::<Value>().await?;
    assert!(initial["events"].as_array().is_none_or(Vec::is_empty));
    let reply = |token: &str, markdown: &str| {
        http.post(format!(
            "{base}/v1alpha1/boards/{board}/threads/{thread}/messages:write"
        ))
        .bearer_auth(token)
        .json(&json!({"reply":{"content":{"markdown":markdown}}}))
    };
    let posted = reply(reader, "Proposed follow-up")
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    let comment = posted["messageId"].as_str().unwrap();
    let change =
        |token: &str, action: Value| client(reqwest::Method::POST, "collaboration:change", token).json(&action);
    assert!(
        !change(reader, json!({"pinMessageId":comment}))
            .send()
            .await?
            .status()
            .is_success()
    );
    assert_eq!(
        change(owner, json!({"pinMessageId":comment}))
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?["pinnedMessageIds"],
        json!([comment])
    );
    for _ in 0..2 {
        let result = change(reader, json!({"addReaction":{"messageId":comment,"content":"rocket"}}))
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        assert_eq!(result["reactions"][0]["count"], 1);
        assert_eq!(result["reactions"][0]["viewerReacted"], true);
    }
    let manager_view = client(reqwest::Method::GET, "collaboration", owner)
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_ne!(manager_view["reactions"][0]["viewerReacted"], true);
    assert_eq!(
        change(owner, json!({"lock":{"reason":"resolved"}}))
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?["locked"],
        true
    );
    assert_eq!(
        reply(reader, "locked write").send().await?.json::<Value>().await?["code"],
        "permission_denied"
    );
    reply(owner, "Manager summary").send().await?.error_for_status()?;
    let inbox = notify().send().await?.error_for_status()?.json::<Value>().await?;
    let kinds: Vec<_> = inbox["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["kind"].as_str())
        .collect();
    assert!(
        kinds.contains(&"message.posted")
            && kinds.contains(&"comment.pinned")
            && kinds.contains(&"conversation.locked")
    );
    let next = notify()
        .query(&[("after", inbox["cursor"].as_str().unwrap())])
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert!(next["events"].as_array().is_none_or(Vec::is_empty));
    change(owner, json!({"unlock":{}})).send().await?.error_for_status()?;
    change(
        reader,
        json!({"removeReaction":{"messageId":comment,"content":"rocket"}}),
    )
    .send()
    .await?
    .error_for_status()?;
    change(owner, json!({"unpinMessageId":comment}))
        .send()
        .await?
        .error_for_status()?;
    subscribe(reader, false).send().await?.error_for_status()?;
    assert_eq!(
        notify().send().await?.json::<Value>().await?["code"],
        "permission_denied"
    );
    subscribe(reader, true).send().await?.error_for_status()?;
    http.post(mutate)
        .bearer_auth(owner)
        .json(&json!({"revokeGrantId":"participant"}))
        .send()
        .await?
        .error_for_status()?;
    assert!(!notify().send().await?.status().is_success());
    Ok(())
}

#[tokio::test]
async fn transfer_redirect_respects_both_boards_over_rest_connect_and_grpc() -> anyhow::Result<()> {
    Box::pin(exercise_transfer_redirect(None)).await
}

#[tokio::test]
async fn transfer_redirect_uses_independent_board_stores_over_rest_connect_and_grpc() -> anyhow::Result<()> {
    let destination = common::Server::start().await;
    Box::pin(exercise_transfer_redirect(Some(&destination))).await
}

async fn exercise_transfer_redirect(destination: Option<&common::Server>) -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    });
    let store = Store::open(broker.jetstream().await).await?;
    let a = format!("brd_{}", Ulid::generate().to_string().to_lowercase());
    let b = format!("brd_{}", Ulid::generate().to_string().to_lowercase());
    let store = match destination {
        Some(peer) => store.with_board_routes([(b.clone(), peer.jetstream().await)])?,
        None => store,
    };
    let gateway = Gateway {
        store: store.clone(),
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, gateway.router()).await });
    let sdk = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    let grpc = board_client::connect(&endpoint, Protocol::Grpc, Some(&auth.observer), None)?;
    let owner = auth.caller(&store, &a, &auth.owner, None).await?;
    let observer = auth.caller(&store, &a, &auth.observer, None).await?;
    for board in [&a, &b] {
        store
            .for_board(board)
            .await?
            .mutate_board(board, &owner, BoardAction::Create { name: "Project".into() })
            .await?;
    }
    store
        .mutate_board(
            &a,
            &owner,
            BoardAction::Grant(Grant {
                id: "observer".into(),
                grantee: Grantee::Individual(observer.access.principal.clone()),
                permissions: [Permission::Read].into(),
                pattern: ChannelPattern::Everywhere,
            }),
        )
        .await?;
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    http.put(format!("{endpoint}/v1alpha1/boards/{a}/issue-forms/report"))
        .bearer_auth(&auth.owner)
        .json(
            &serde_json::json!({"form":{"name":"Report","channel":"dev","defaultTitle":"Move across boards",
            "elements":[{"question":{"id":"evidence","label":"Evidence","upload":{}}}]}}),
        )
        .send()
        .await?
        .error_for_status()?;
    let made = sdk
        .submit_issue_form(serde_json::from_value::<api::SubmitIssueFormRequest>(
            serde_json::json!({
                "boardId":a, "id":"report", "formRevision":"1", "idempotencyKey":"new-report",
                "answers":{"evidence":{"uploads":{"values":[{"name":"report.txt","content":"cmVwb3J0"}]}}}
            }),
        )?)
        .await?
        .into_owned();
    let path = format!("{endpoint}/v1alpha1/boards/{a}/issues/1");
    let upload = api::CreateIssueArtifactRequest {
        board_id: a.clone(),
        issue_id: made.id.clone(),
        name: "Release diagram".into(),
        body: "![Release](./release.png)".into(),
        attachments: vec![api::IssueFormUpload {
            name: "release.png".into(),
            content: b"\x89PNG\r\n\x1a\n".to_vec(),
            ..Default::default()
        }],
        idempotency_key: Some("diagram".into()),
        ..Default::default()
    };
    let diagram = sdk.create_issue_artifact(upload.clone()).await?.into_owned();
    assert_eq!(
        sdk.create_issue_artifact(upload.clone()).await?.into_owned().id,
        diagram.id
    );
    let mut invalid = upload;
    invalid.idempotency_key = None;
    invalid.kind = api::IssueArtifactKind::Link.into();
    assert_eq!(
        sdk.create_issue_artifact(invalid.clone()).await.unwrap_err().code,
        ErrorCode::InvalidArgument
    );
    invalid.kind = api::IssueArtifactKind::Plan.into();
    invalid.attachments[0].content = b"plain text".to_vec();
    assert_eq!(
        sdk.create_issue_artifact(invalid).await.unwrap_err().code,
        ErrorCode::InvalidArgument
    );
    let id = &diagram.attachments[0].id;
    let media = |board: &str| api::GetArtifactMediaRequest {
        board_id: board.into(),
        issue_id: made.id.clone(),
        artifact_number: diagram.number,
        revision: 1,
        media_id: id.clone(),
        ..Default::default()
    };
    assert_eq!(
        grpc.get_artifact_media(media(&a)).await?.into_owned().content,
        b"\x89PNG\r\n\x1a\n"
    );
    assert!(
        http.get(&path)
            .bearer_auth(&auth.observer)
            .send()
            .await?
            .status()
            .is_success()
    );
    let moved = sdk
        .transfer_issue(api::TransferIssueRequest {
            board_id: a.clone(),
            issue_id: "1".into(),
            destination_board_id: b.clone(),
            if_revision: Some(1),
            idempotency_key: Some("relocate".into()),
            ..Default::default()
        })
        .await?
        .into_owned();
    assert_eq!(moved.destination.as_option().unwrap().issue_id, made.id);
    let response = http.get(&path).bearer_auth(&auth.owner).send().await?;
    assert_eq!(response.status(), reqwest::StatusCode::TEMPORARY_REDIRECT);
    assert_eq!(response.headers()["location"], format!("/v1alpha1/boards/{b}/issues/1"));
    let denied = http.get(&path).bearer_auth(&auth.observer).send().await?;
    assert_eq!(denied.status(), reqwest::StatusCode::NOT_FOUND);
    assert!(denied.headers().get("location").is_none());
    assert!(!denied.text().await?.contains(&b));
    let location = api::ResolveIssueLocationRequest {
        board_id: a.clone(),
        issue_id: "1".into(),
        ..Default::default()
    };
    assert_eq!(
        sdk.resolve_issue_location(location.clone())
            .await?
            .into_owned()
            .board_id,
        b
    );
    assert_eq!(
        grpc.resolve_issue_location(location).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    store
        .mutate_board(
            &a,
            &owner,
            BoardAction::Revoke {
                grant_id: "observer".into(),
            },
        )
        .await?;
    store
        .for_board(&b)
        .await?
        .mutate_board(
            &b,
            &owner,
            BoardAction::Grant(Grant {
                id: "reader".into(),
                grantee: Grantee::Individual(observer.access.principal),
                permissions: [Permission::Read].into(),
                pattern: ChannelPattern::Everywhere,
            }),
        )
        .await?;
    let bytes = |board: &str| api::GetIssueAttachmentRequest {
        board_id: board.into(),
        issue_id: made.id.clone(),
        number: 1,
        ..Default::default()
    };
    assert_eq!(
        grpc.get_artifact_media(media(&a)).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    assert_eq!(
        grpc.get_artifact_media(media(&b)).await?.into_owned().content,
        b"\x89PNG\r\n\x1a\n"
    );
    assert_eq!(
        grpc.get_issue_attachment(bytes(&b))
            .await?
            .into_owned()
            .content
            .as_slice(),
        b"report"
    );
    assert_eq!(
        grpc.get_issue_attachment(bytes(&a)).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    let metadata = http
        .get(format!("{endpoint}/v1alpha1/boards/{b}/issues/1"))
        .bearer_auth(&auth.observer)
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    assert!(!metadata.contains(&a));
    assert!(metadata.contains("report.txt"));
    let download = format!("{endpoint}/v1alpha1/boards/{b}/issues/1/attachments/1/download");
    assert_eq!(
        http.get(&download)
            .bearer_auth(&auth.observer)
            .send()
            .await?
            .error_for_status()?
            .bytes()
            .await?
            .as_ref(),
        b"report"
    );
    store
        .for_board(&b)
        .await?
        .mutate_board(
            &b,
            &owner,
            BoardAction::Revoke {
                grant_id: "reader".into(),
            },
        )
        .await?;
    assert_eq!(
        http.get(&download).bearer_auth(&auth.observer).send().await?.status(),
        reqwest::StatusCode::NOT_FOUND
    );
    assert_eq!(
        grpc.get_artifact_media(media(&b)).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    sdk.delete_issue_artifact(api::DeleteIssueArtifactRequest {
        board_id: b.clone(),
        issue_id: made.id.clone(),
        artifact_number: diagram.number,
        ..Default::default()
    })
    .await?;
    assert_eq!(
        sdk.get_artifact_media(media(&b)).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    let base = format!("{endpoint}/v1alpha1/boards/{b}");
    let current = format!("{base}/issues/1");
    let as_owner = |url: String| http.get(url).bearer_auth(&auth.owner);
    let create = |url: String, value: serde_json::Value| http.post(url).bearer_auth(&auth.owner).json(&value);
    let sibling: serde_json::Value = create(
        format!("{base}/issues"),
        serde_json::json!({"channel":"dev","title":"Surviving sibling"}),
    )
    .send()
    .await?
    .error_for_status()?
    .json()
    .await?;
    create(
        format!("{current}/relationships:change"),
        serde_json::json!({"setParent":{"parentIssueId":sibling["id"]}}),
    )
    .send()
    .await?
    .error_for_status()?;
    let note:serde_json::Value = create(format!("{current}/artifacts"), serde_json::json!({"name":"Confidential fixture","body":"Original","attachments":[{"name":"draft.gif","content":"R0lGODlh"}]})).send().await?.error_for_status()?.json().await?;
    let comment: serde_json::Value = create(
        format!("{base}/threads/{}/messages:write", made.thread_id),
        serde_json::json!({"reply":{"content":{"markdown":"Fixture reply"}}}),
    )
    .send()
    .await?
    .error_for_status()?
    .json()
    .await?;
    let revision = sdk
        .get_issue(api::GetIssueRequest {
            board_id: b.clone(),
            issue_id: made.id.clone(),
            ..Default::default()
        })
        .await?
        .into_owned()
        .revision;
    let request = api::DeleteIssueRequest {
        board_id: b.clone(),
        issue_id: made.id.clone(),
        if_revision: revision,
        ..Default::default()
    };
    let mut stale = request.clone();
    stale.if_revision = revision + 1;
    assert!(sdk.delete_issue(stale).await.is_err());
    let removed = sdk.delete_issue(request.clone()).await?.into_owned();
    assert_eq!(removed.revision, revision + 1);
    assert_eq!(removed, sdk.delete_issue(request).await?.into_owned());
    for url in [
        current.clone(),
        path.clone(),
        format!("{current}:location"),
        format!("{path}:location"),
        format!("{current}/relationships"),
        format!("{current}/collaboration"),
        format!("{current}/suggestions"),
        format!("{current}/artifacts"),
        format!("{current}/artifacts/{}/versions/1", note["number"].as_str().unwrap()),
        format!(
            "{current}/artifacts/{}/versions/1/media/{}",
            note["number"].as_str().unwrap(),
            note["attachments"][0]["id"].as_str().unwrap()
        ),
        download,
        format!("{current}/attachments/1"),
        format!("{base}/issue-comments/{}", comment["messageId"].as_str().unwrap()),
        format!("{base}/events/{}", comment["cursor"].as_str().unwrap()),
        format!("{base}/threads/{}", made.thread_id),
    ] {
        assert!(
            as_owner(url.clone()).send().await?.status().is_client_error(),
            "deleted resource visible at {url}"
        );
    }
    let audit = api::GetIssueDeletionRequest {
        board_id: b.clone(),
        issue_id: "1".into(),
        ..Default::default()
    };
    assert_eq!(sdk.get_issue_deletion(audit.clone()).await?.into_owned(), removed);
    assert_eq!(
        grpc.get_issue_deletion(audit).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    for url in [
        format!("{base}/issues"),
        format!("{base}/threads?channel=dev"),
        format!("{base}/issues/2/relationships"),
        format!("{base}/issue-comments"),
    ] {
        let page = as_owner(url).send().await?.error_for_status()?.text().await?;
        assert!(!page.contains(&made.id));
        assert!(!page.contains(&made.thread_id));
        assert!(!page.contains("Fixture reply"));
    }
    for (url, request) in [
        (
            format!("{base}/issues:search"),
            serde_json::json!({"query":"Move across boards"}),
        ),
        (format!("{base}/events:read"), serde_json::json!({"limit":100})),
    ] {
        let page = create(url, request).send().await?.error_for_status()?.text().await?;
        assert!(!page.contains(&made.id));
        assert!(!page.contains(&made.thread_id));
        assert!(!page.contains("Confidential fixture"));
    }
    let next = create(
        format!("{base}/issues"),
        serde_json::json!({"channel":"dev","title":"Next issue"}),
    )
    .send()
    .await?
    .error_for_status()?
    .json::<serde_json::Value>()
    .await?;
    assert_eq!(next["number"], "3");
    server.abort();
    Ok(())
}
