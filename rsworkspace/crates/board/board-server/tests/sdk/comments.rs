use super::{Gateway, Store, TestAuthority, api, common};
use anyhow::{Context, Result};
use connectrpc::{ErrorCode, Protocol};
use serde_json::{Value, json};
use std::sync::Arc;
use ulid::Ulid;

#[tokio::test]
async fn board_comment_endpoints_filter_paginate_edit_and_revoke() -> Result<()> {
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
    let board = format!("brd_{}", Ulid::generate().to_string().to_lowercase());
    let owner = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    let reader = board_client::connect(&endpoint, Protocol::Grpc, Some(&auth.observer), None)?;
    owner
        .mutate_board(serde_json::from_value(
            json!({"boardId":board,"createName":"Comments"}),
        )?)
        .await?;
    owner.mutate_board(serde_json::from_value(json!({"boardId":board,"grant":{"id":"shared-owner","pattern":"shared","grantee":{"person":"owner"},"permissions":["PERMISSION_READ","PERMISSION_POST","PERMISSION_LABEL","PERMISSION_MANAGE"]}}))?).await.context("grant owner shared channel management")?;
    owner.mutate_board(serde_json::from_value(json!({"boardId":board,"grant":{"id":"reader","pattern":"shared","grantee":{"person":"observer"},"permissions":["PERMISSION_READ","PERMISSION_POST"]}}))?).await?;
    let http = reqwest::Client::new();
    let base = format!("{endpoint}/v1alpha1/boards/{board}");
    let mut posted = Vec::new();
    for (channel, title, labels) in [
        ("shared", "One", vec!["bug", "rust"]),
        ("hidden", "Two", vec!["private"]),
        ("shared", "Three", vec!["bug", "sdk"]),
    ] {
        let issue = owner
            .create_issue(serde_json::from_value(
                json!({"boardId":board,"channel":channel,"title":title,"labels":labels,"milestone":"v1"}),
            )?)
            .await
            .context("create issue in test channel")?
            .into_owned();
        let message = http
            .post(format!("{base}/threads/{}/messages:write", issue.thread_id))
            .bearer_auth(&auth.owner)
            .json(&json!({"reply":{"content":{"markdown":title}}}))
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        posted.push((
            issue,
            message["messageId"].as_str().context("reply ID")?.to_string(),
            message["cursor"].as_str().context("reply cursor")?.to_string(),
        ));
    }
    let ordinary = format!("thr_{}", Ulid::generate().to_string().to_lowercase());
    for action in [
        json!({"post":{"channel":"shared","content":{"markdown":"Independent discussion"}}}),
        json!({"reply":{"content":{"markdown":"Ordinary reply"}}}),
    ] {
        let response = http
            .post(format!("{base}/threads/{ordinary}/messages:write"))
            .bearer_auth(&auth.owner)
            .json(&action)
            .send()
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?;
        let id = response["messageId"].as_str().context("ordinary message")?;
        let read = api::GetIssueCommentRequest {
            board_id: board.clone(),
            comment_id: id.to_owned(),
            ..Default::default()
        };
        assert_eq!(
            reader.get_issue_comment(read).await.unwrap_err().code,
            ErrorCode::NotFound
        );
    }
    let comments = |after| api::ListIssueCommentsRequest {
        board_id: board.clone(),
        page_size: 1,
        after,
        ..Default::default()
    };
    let one = reader.list_issue_comments(comments(None)).await?.into_owned();
    assert_eq!(one.comments.len(), 1);
    let first = &one.comments[0];
    assert_eq!(first.message.as_option().unwrap().id, posted[0].1);
    assert_eq!(first.issue_number, 1);
    assert_eq!(first.thread_id, posted[0].0.thread_id);
    assert_eq!(first.created_cursor, posted[0].2);
    let two = reader
        .list_issue_comments(comments(one.next_cursor.clone()))
        .await?
        .into_owned();
    assert_eq!(two.comments[0].message.as_option().unwrap().id, posted[2].1);
    assert!(two.next_cursor.is_none());
    let get = |id: &str| api::GetIssueCommentRequest {
        board_id: board.clone(),
        comment_id: id.into(),
        ..Default::default()
    };
    assert_eq!(
        reader.get_issue_comment(get(&posted[1].1)).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    assert_eq!(
        reader
            .get_issue_comment(get(&posted[0].0.thread_id))
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );
    let event = |cursor: &str| api::GetBoardEventRequest {
        board_id: board.clone(),
        cursor: cursor.into(),
        ..Default::default()
    };
    assert_eq!(
        reader.get_board_event(event(&posted[0].2)).await?.into_owned().cursor,
        posted[0].2
    );
    assert_eq!(
        reader.get_board_event(event(&posted[1].2)).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    assert_eq!(
        reader.get_board_event(event("bad-cursor")).await.unwrap_err().code,
        ErrorCode::InvalidArgument
    );
    let labels = |after| api::ListMilestoneLabelsRequest {
        board_id: board.clone(),
        milestone: "v1".into(),
        page_size: 2,
        after_label: after,
        ..Default::default()
    };
    let page = reader.list_milestone_labels(labels(None)).await?.into_owned();
    assert_eq!(page.labels, ["bug", "rust"]);
    let page = reader
        .list_milestone_labels(labels(page.next_after_label))
        .await?
        .into_owned();
    assert_eq!(page.labels, ["sdk"]);
    let path = format!("{base}/issue-comments/{}", posted[0].1);
    let patch = || {
        http.patch(&path)
            .json(&json!({"ifRevision":"1","content":{"markdown":"corrected"}}))
    };
    assert_eq!(
        patch().bearer_auth(&auth.observer).send().await?.status(),
        reqwest::StatusCode::FORBIDDEN
    );
    patch().bearer_auth(&auth.owner).send().await?.error_for_status()?;
    assert_eq!(
        patch().bearer_auth(&auth.owner).send().await?.json::<Value>().await?["code"],
        "aborted"
    );
    let read: Value = http
        .get(&path)
        .bearer_auth(&auth.observer)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(read["message"]["content"]["markdown"], "corrected");
    assert_eq!(read["createdCursor"], posted[0].2);
    http.delete(&path)
        .bearer_auth(&auth.owner)
        .query(&[("ifRevision", "2")])
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        reader.get_issue_comment(get(&posted[0].1)).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    let historic = reader.get_board_event(event(&posted[0].2)).await?.into_owned();
    assert!(historic.message.as_option().unwrap().content.as_option().is_none());
    let visible = reader.list_issue_comments(comments(None)).await?.into_owned();
    assert_eq!(visible.comments[0].message.as_option().unwrap().id, posted[2].1);
    owner
        .mutate_board(serde_json::from_value(
            json!({"boardId":board,"revokeGrantId":"reader"}),
        )?)
        .await?;
    assert_eq!(
        reader.get_board_event(event(&posted[2].2)).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    assert_eq!(
        reader.get_issue_comment(get(&posted[2].1)).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    assert!(
        reader
            .list_issue_comments(comments(one.next_cursor))
            .await?
            .into_owned()
            .comments
            .is_empty()
    );
    assert!(
        reader
            .list_milestone_labels(labels(None))
            .await?
            .into_owned()
            .labels
            .is_empty()
    );
    server.abort();
    Ok(())
}
