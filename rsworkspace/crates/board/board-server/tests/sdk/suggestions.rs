use board_client::{BoardClient, trogonai::board::v1alpha1 as api};
use connectrpc::ErrorCode;
use serde_json::json;

pub async fn verify(
    client: &BoardClient,
    grpc: &BoardClient,
    guest: &BoardClient,
    endpoint: &str,
    credential: &str,
    board: &str,
) {
    let issue = client
        .create_issue(api::CreateIssueRequest {
            board_id: board.into(),
            channel: "ops".into(),
            title: "Review a proposal".into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    let http = reqwest::Client::new();
    let base = format!("{endpoint}/v1alpha1/boards/{board}/issues/{}/suggestions", issue.id);
    let proposal = http
        .post(&base)
        .bearer_auth(credential)
        .header("idempotency-key", "suggest-close")
        .json(&json!({"action":{"closeIssue":"completed"},"rationale":"The fix shipped","confidence":"HIGH"}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<api::IssueSuggestion>()
        .await
        .unwrap();
    assert_eq!(proposal.state, "pending");
    let list = api::ListIssueSuggestionsRequest {
        board_id: board.into(),
        issue_id: issue.id.clone(),
        ..Default::default()
    };
    assert_eq!(
        grpc.list_issue_suggestions(list.clone())
            .await
            .unwrap()
            .into_owned()
            .suggestions,
        std::slice::from_ref(&proposal)
    );
    assert!(matches!(
        guest.list_issue_suggestions(list.clone()).await.unwrap_err().code,
        ErrorCode::NotFound | ErrorCode::PermissionDenied
    ));
    let req = api::ReviewIssueSuggestionRequest {
        board_id: board.into(),
        issue_id: issue.id.clone(),
        id: proposal.id.clone(),
        idempotency_key: Some("review-close".into()),
        ..Default::default()
    };
    let applied = grpc.approve_issue_suggestion(req.clone()).await.unwrap().into_owned();
    assert_eq!(applied.state, "approved");
    assert_eq!(applied.issue_event_revision, Some(issue.revision + 1));
    assert_eq!(
        client.approve_issue_suggestion(req).await.unwrap().into_owned(),
        applied
    );
    assert!(
        client
            .list_issue_suggestions(list.clone())
            .await
            .unwrap()
            .into_owned()
            .suggestions
            .is_empty()
    );
    let all = http
        .get(&base)
        .bearer_auth(credential)
        .query(&[("state", "all"), ("action", "close_issue")])
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<api::IssueSuggestionPage>()
        .await
        .unwrap();
    assert_eq!(all.suggestions, [applied]);
    let issue = grpc
        .get_issue(api::GetIssueRequest {
            board_id: board.into(),
            issue_id: issue.id,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert_eq!(issue.state.as_known(), Some(api::IssueState::Closed));
}
