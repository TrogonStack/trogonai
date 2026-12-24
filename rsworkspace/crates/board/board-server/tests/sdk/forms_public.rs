use base64::{Engine, engine::general_purpose::STANDARD};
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
    nats: &async_nats::Client,
) {
    let url = format!("{endpoint}/v1alpha1/boards/{board}/issue-forms/deployment");
    let http = reqwest::Client::new();
    let definition = json!({"form":{"name":"Deployment report","channel":"ops","defaultTitle":"Deployment report",
        "elements":[{"question":{"id":"details","label":"Details","required":true,"textarea":{}}},
        {"question":{"id":"files","label":"Files","upload":{}}},
        {"question":{"id":"extra","label":"More files","upload":{}}},
        {"question":{"id":"environment","label":"Environment","select":{"values":["prod","staging"]},"defaultAnswer":{"choice":"staging"}}}] }});
    let res = http
        .put(&url)
        .bearer_auth(credential)
        .json(&definition)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let form = res.json::<api::IssueFormDefinition>().await.unwrap();
    assert_eq!(form.revision, 1);
    let lookup = api::GetIssueFormRequest {
        board_id: board.into(),
        id: "deployment".into(),
        ..Default::default()
    };
    assert_eq!(grpc.get_issue_form(lookup.clone()).await.unwrap().into_owned(), form);
    assert_eq!(
        guest.get_issue_form(lookup.clone()).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    let visible = client
        .list_issue_forms(api::ListIssueFormsRequest {
            board_id: board.into(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_owned();
    assert!(visible.forms.contains(&form));
    let file_bytes: Vec<_> = (0..256 * 1024).map(|i| ((i * 17 + i / 53) % 256) as u8).collect();
    let filename = "résumé Ω.html";
    let file = json!({"name":filename, "content":STANDARD.encode(&file_bytes)});
    let mut submission = json!({"boardId":board,"id":"deployment","formRevision":"1","idempotencyKey":"submit-deployment",
        "answers":{"details":{"text":"Restart completed"},"files":{"uploads":{"values":[file]}},"extra":{"uploads":{"values":[file]}}}});
    let parse = |value| serde_json::from_value::<api::SubmitIssueFormRequest>(value).unwrap();
    let request = parse(submission.clone());
    for (field, values) in [
        ("extra", json!([file, {"name":"overflow","content":"YQ=="}])),
        (
            "files",
            json!([{"name":"large","content":STANDARD.encode(vec![0u8; 256 * 1024 + 1])}]),
        ),
        ("files", serde_json::to_value(vec![json!({"name":"empty"}); 9]).unwrap()),
        ("files", json!([{"name":"../invalid","content":""}])),
    ] {
        let mut invalid = submission.clone();
        invalid["answers"][field]["uploads"]["values"] = values;
        assert_eq!(
            client.submit_issue_form(parse(invalid)).await.unwrap_err().code,
            ErrorCode::InvalidArgument
        );
    }
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("Authorization", format!("Bearer {credential}").as_str());
    headers.insert("Content-Type", grpc_nats_micro::ContentType::Json.header_value());
    let reply = nats
        .request_with_headers(
            "trogonai.board.v1alpha1.SubmitIssueForm",
            headers,
            serde_json::to_vec(&submission).unwrap().into(),
        )
        .await
        .unwrap();
    let created: api::Issue = serde_json::from_slice(&reply.payload).unwrap();
    let issue = client.submit_issue_form(request.clone()).await.unwrap().into_owned();
    assert_eq!(created, issue);
    assert!(issue.body.contains("Restart completed") && issue.body.contains("staging"));
    assert_eq!(issue.attachments.len(), 2);
    let mut proposal = grpc
        .prepare_issue_clone(
            serde_json::from_value(json!({"boardId":board,"issueId":issue.id,"destinationBoardId":board})).unwrap(),
        )
        .await
        .unwrap()
        .into_owned();
    let mut draft = proposal.draft.into_option().unwrap();
    assert_eq!(draft.body, issue.body);
    draft.title = "Editable deployment copy".into();
    draft.idempotency_key = Some("form-issue-clone".into());
    proposal.draft = Some(draft).into();
    let copy = client.clone_issue(proposal).await.unwrap().into_owned();
    assert!(copy.attachments.is_empty());
    assert_eq!(copy.title, "Editable deployment copy");
    assert_ne!(copy.id, issue.id);
    assert!(serde_json::to_vec(&issue).unwrap().len() < 4096);
    assert_eq!(issue.attachments[0].size, file_bytes.len() as u32);
    assert_eq!(issue.attachments[1].name, filename);
    submission["answers"]["extra"]["uploads"]["values"][0]["content"] = json!("AA==");
    assert_eq!(
        grpc.submit_issue_form(parse(submission)).await.unwrap_err().code,
        ErrorCode::AlreadyExists
    );
    let attachment = api::GetIssueAttachmentRequest {
        board_id: board.into(),
        issue_id: issue.id.clone(),
        number: 2,
        ..Default::default()
    };
    let downloaded = grpc
        .get_issue_attachment(attachment.clone())
        .await
        .unwrap()
        .into_owned();
    assert_eq!(downloaded.name, filename);
    assert!(downloaded.content == file_bytes);
    let download_url = format!(
        "{endpoint}/v1alpha1/boards/{board}/issues/{}/attachments/1/download",
        issue.number
    );
    assert_eq!(http.get(&download_url).send().await.unwrap().status(), 401);
    let resp = http
        .get(&download_url)
        .bearer_auth(credential)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(resp.headers()["content-type"], "application/octet-stream");
    assert_eq!(resp.headers()["x-content-type-options"], "nosniff");
    assert!(
        resp.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("sandbox")
    );
    assert!(resp.headers()["cache-control"].to_str().unwrap().contains("no-store"));
    let disposition = resp.headers()["content-disposition"].to_str().unwrap();
    assert!(
        disposition.starts_with("attachment;")
            && disposition.contains("filename*=UTF-8''r%C3%A9sum%C3%A9%20%CE%A9%2Ehtml")
    );
    assert!(resp.bytes().await.unwrap().as_ref() == file_bytes.as_slice());
    client.mutate_board(serde_json::from_value(json!({"boardId":board,"grant":{"id":"download","pattern":"ops","grantee":{"person":"observer"},"permissions":["PERMISSION_READ"]}})).unwrap()).await.unwrap();
    assert_eq!(
        guest
            .get_issue_attachment(attachment.clone())
            .await
            .unwrap()
            .into_owned()
            .name,
        filename
    );
    client
        .mutate_board(serde_json::from_value(json!({"boardId":board, "revokeGrantId":"download"})).unwrap())
        .await
        .unwrap();
    assert_eq!(
        guest.get_issue_attachment(attachment).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    let response = http
        .delete(&url)
        .query(&[("ifRevision", "1")])
        .bearer_auth(credential)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(response.json::<api::DeletedIssueForm>().await.unwrap().revision, 2);
    assert_eq!(grpc.submit_issue_form(request).await.unwrap().into_owned(), issue);
    assert_eq!(
        client.get_issue_form(lookup).await.unwrap_err().code,
        ErrorCode::NotFound
    );
}
