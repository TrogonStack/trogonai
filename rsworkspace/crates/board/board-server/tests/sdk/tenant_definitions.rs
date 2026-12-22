use super::{Gateway, Store, TestAuthority, api, common};
use anyhow::Result;
use board_domain::tenant_definitions::constants::{
    BUG_ID, EFFORT_ID, FEATURE_ID, HIGH_PRIORITY_ID, LOW_EFFORT_ID, PRIORITY_ID, START_DATE_ID, TARGET_DATE_ID, TASK_ID,
};
use connectrpc::{ErrorCode, Protocol};
use serde_json::json;
use std::sync::Arc;
use ulid::Ulid;

const DEFECT_ID: &str = "def_00000000000000000000000001";
const ESTIMATE_ID: &str = "def_00000000000000000000000002";
const DATE_ID: &str = "def_00000000000000000000000003";
const NOTES_ID: &str = "def_00000000000000000000000004";

async fn serve(
    broker: &common::Server,
) -> Result<(String, Arc<TestAuthority>, tokio::task::JoinHandle<std::io::Result<()>>)> {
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
    Ok((endpoint, auth, server))
}

#[tokio::test]
async fn personal_tenant_administrator_can_onboard_before_creating_a_board() -> Result<()> {
    let broker = common::Server::start().await;
    let (endpoint, auth, server) = serve(&broker).await?;
    let owner = board_client::connect(&endpoint, Protocol::Grpc, Some(&auth.owner), None)?;
    let anonymous = board_client::connect(&endpoint, Protocol::Grpc, None, None)?;
    assert_eq!(
        anonymous
            .initialize_tenant_issue_definitions(Default::default())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unauthenticated
    );
    let url = format!("{endpoint}/v1alpha1/issue-definitions:initialize");
    let all = reqwest::Client::new()
        .post(url)
        .bearer_auth(&auth.owner)
        .json(&json!({}))
        .send()
        .await?
        .error_for_status()?
        .json::<api::TenantIssueDefinitions>()
        .await?;
    let catalog: std::collections::BTreeMap<_, _> = all
        .entries
        .iter()
        .map(|d| (d.id.as_str(), serde_json::to_value(d).unwrap()))
        .collect();
    assert_eq!(
        catalog.keys().copied().collect::<Vec<_>>(),
        [
            BUG_ID,
            TASK_ID,
            FEATURE_ID,
            PRIORITY_ID,
            EFFORT_ID,
            START_DATE_ID,
            TARGET_DATE_ID
        ]
    );
    assert_eq!(catalog[PRIORITY_ID]["field"]["pinUntyped"], true);
    for id in [PRIORITY_ID, EFFORT_ID] {
        assert_eq!(
            catalog[id]["field"]["pinnedTypeIds"],
            json!([BUG_ID, TASK_ID, FEATURE_ID])
        );
    }
    let option_names = |id: &str| {
        catalog[id]["field"]["singleSelect"]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["name"].as_str().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(option_names(PRIORITY_ID), ["Urgent", "High", "Medium", "Low"]);
    assert_eq!(option_names(EFFORT_ID), ["High", "Medium", "Low"]);
    for id in [START_DATE_ID, TARGET_DATE_ID] {
        assert!(catalog[id]["field"]["date"].is_object());
        assert_eq!(catalog[id]["field"]["pinnedTypeIds"], json!([FEATURE_ID]));
    }
    let board = format!("brd_{}", Ulid::generate().to_string().to_lowercase());
    owner
        .mutate_board(serde_json::from_value(
            json!({"boardId":board,"createName":"Personal"}),
        )?)
        .await?;
    let created=owner.create_issue(serde_json::from_value(json!({"boardId":board,"channel":"tasks","title":"First feature","tenantTypeId":FEATURE_ID,
        "tenantFields":{PRIORITY_ID:{"singleSelect":HIGH_PRIORITY_ID},EFFORT_ID:{"singleSelect":LOW_EFFORT_ID},TARGET_DATE_ID:{"date":"2026-12-04"}}}))?).await?.into_owned();
    assert_eq!(created.tenant_option_names[PRIORITY_ID], "High");
    assert_eq!(
        created.pinned_tenant_field_ids,
        [PRIORITY_ID, EFFORT_ID, START_DATE_ID, TARGET_DATE_ID]
    );
    assert_eq!(
        owner
            .initialize_tenant_issue_definitions(Default::default())
            .await?
            .into_owned(),
        all
    );
    server.abort();
    Ok(())
}

#[tokio::test]
async fn shared_fields_and_type_filters_use_current_tenant_and_board_permissions() -> Result<()> {
    let broker = common::Server::start().await;
    let (endpoint, auth, server) = serve(&broker).await?;
    let owner = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    let reader = board_client::connect(&endpoint, Protocol::Grpc, Some(&auth.observer), None)?;
    let http = reqwest::Client::new();
    let url = format!("{endpoint}/v1alpha1/issue-definitions");
    for (id, payload) in [
        (DEFECT_ID, json!({"name":"Defect","issueType":{"color":"aa0000"}})),
        (
            ESTIMATE_ID,
            json!({"name":"Estimate","field":{"number":{},"pinnedTypeIds":[DEFECT_ID]}}),
        ),
        (
            DATE_ID,
            json!({"name":"Start","field":{"date":{},"visibility":"public"}}),
        ),
        (NOTES_ID, json!({"name":"Notes","field":{"text":{}}})),
    ] {
        let response = http
            .put(format!("{url}/{id}"))
            .bearer_auth(&auth.owner)
            .json(&json!({"definition":payload}))
            .send()
            .await?
            .error_for_status()?;
        assert_eq!(response.json::<api::TenantIssueDefinition>().await?.revision, 1);
    }
    let defs = reader
        .list_tenant_issue_definitions(Default::default())
        .await?
        .into_owned();
    assert_eq!(defs.entries.len(), 4);
    let all = http
        .get(&url)
        .query(&[("includeRetired", "true")])
        .bearer_auth(&auth.owner)
        .send()
        .await?
        .error_for_status()?
        .json::<api::TenantIssueDefinitions>()
        .await?;
    assert_eq!(all.entries.len(), 4);
    let mut boards = Vec::new();
    for name in ["Visible", "Private"] {
        let b = format!("brd_{}", Ulid::generate().to_string().to_lowercase());
        owner
            .mutate_board(serde_json::from_value(json!({"boardId":b,"createName":name}))?)
            .await?;
        let created=owner.create_issue(serde_json::from_value(json!({"boardId":b,"channel":"eng","title":"Estimate work",
            "tenantTypeId":DEFECT_ID,"tenantFields":{ESTIMATE_ID:{"number":2.5},NOTES_ID:{"text":"detail"},DATE_ID:{"date":"2026-11-01"}}}))?).await?.into_owned();
        assert_eq!(created.tenant_type_name.as_deref(), Some("Defect"));
        assert_eq!(created.pinned_tenant_field_ids, [ESTIMATE_ID]);
        assert_eq!(created.tenant_field_names[ESTIMATE_ID], "Estimate");
        boards.push(b);
    }
    let b = &boards[0];
    owner.mutate_board(serde_json::from_value(json!({"boardId":b,"grant":{"id":"members","pattern":"*","grantee":{"everyone":{}},"permissions":["PERMISSION_READ"]}}))?).await?;
    let req: api::DiscoverIssuesRequest = serde_json::from_value(
        json!({"query":"type:Defect","filter":{"tenantTypeId":DEFECT_ID,"tenantFields":{ESTIMATE_ID:{"number":2.5}}}}),
    )?;
    assert_eq!(owner.discover_issues(req.clone()).await?.into_owned().issues.len(), 2);
    let hits = reader.discover_issues(req.clone()).await?.into_owned().issues;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].board_id, *b);
    assert_eq!(hits[0].issue.as_option().unwrap().tenant_field_names[NOTES_ID], "Notes");
    assert_eq!(
        reader
            .update_issue(serde_json::from_value(
                json!({"boardId":b,"issueId":"1","patch":{"tenantFields":{ESTIMATE_ID:{"number":3}}}})
            )?)
            .await
            .unwrap_err()
            .code,
        ErrorCode::PermissionDenied
    );
    assert_eq!(
        owner
            .update_issue(serde_json::from_value(
                json!({"boardId":b,"issueId":"1","patch":{"tenantFields":{DATE_ID:{"date":"2026-02-31"}}}})
            )?)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidArgument
    );
    let updated=owner.update_issue(serde_json::from_value(json!({"boardId":b,"issueId":"1","ifRevision":"1","patch":{"tenantFields":{ESTIMATE_ID:{"number":3}},"clearTenantFields":[NOTES_ID]}}))?).await?.into_owned();
    assert!(!updated.tenant_fields.contains_key(NOTES_ID));
    assert!(reader.discover_issues(req).await?.into_owned().issues.is_empty());
    let stale = owner
        .delete_tenant_issue_definition(api::DeleteTenantIssueDefinitionRequest {
            id: DEFECT_ID.into(),
            if_revision: 0,
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(stale.code, ErrorCode::Aborted);
    super::multi_select_tests::multi_select_membership(&owner, &reader, &boards[0], &boards[1]).await?;
    transfer_shared_assignments(&owner, &reader, &boards[0], &boards[1]).await?;
    server.abort();
    Ok(())
}

async fn transfer_shared_assignments(
    owner: &board_client::BoardClient,
    reader: &board_client::BoardClient,
    source: &str,
    destination: &str,
) -> Result<()> {
    let source_issue: api::GetIssueRequest = serde_json::from_value(json!({"boardId":source,"issueId":"1"}))?;
    let before = reader.get_issue(source_issue.clone()).await?.into_owned();
    assert_eq!(before.tenant_type_name.as_deref(), Some("Defect"));
    for (id, definition) in [
        (
            DEFECT_ID,
            json!({"name":"Defect","retired":true,"issueType":{"color":"aa0000"}}),
        ),
        (
            ESTIMATE_ID,
            json!({"name":"Estimate","retired":true,"field":{"number":{},"pinnedTypeIds":[DEFECT_ID]}}),
        ),
    ] {
        owner
            .save_tenant_issue_definition(serde_json::from_value(
                json!({"id":id,"ifRevision":"1","definition":definition}),
            )?)
            .await?;
    }
    let receipt = owner
        .transfer_issue(serde_json::from_value(json!({
            "boardId":source,"issueId":"1","destinationBoardId":destination,"idempotencyKey":"move-shared"
        }))?)
        .await?
        .into_owned();
    let at = receipt.destination.as_option().unwrap();
    let destination_issue: api::GetIssueRequest =
        serde_json::from_value(json!({"boardId":destination,"issueId":at.issue_id}))?;
    assert_eq!(at.issue_id, before.id);
    let hidden = owner.get_issue(destination_issue.clone()).await?.into_owned();
    assert!(hidden.tenant_type_id.is_none());
    assert!(!hidden.tenant_fields.contains_key(ESTIMATE_ID));
    for coordinate in [source_issue.clone(), destination_issue.clone()] {
        assert_eq!(
            reader.get_issue(coordinate).await.unwrap_err().code,
            ErrorCode::NotFound
        );
    }
    for (id, definition) in [
        (DEFECT_ID, json!({"name":"Incident","issueType":{"color":"aa0000"}})),
        (
            ESTIMATE_ID,
            json!({"name":"Effort","field":{"number":{},"pinnedTypeIds":[DEFECT_ID]}}),
        ),
    ] {
        owner
            .save_tenant_issue_definition(serde_json::from_value(
                json!({"id":id,"ifRevision":"2","definition":definition}),
            )?)
            .await?;
    }
    let filter: api::DiscoverIssuesRequest = serde_json::from_value(json!({"filter":{
        "tenantTypeId":DEFECT_ID,"tenantFields":{ESTIMATE_ID:{"number":3}}
    }}))?;
    assert!(
        reader
            .discover_issues(filter.clone())
            .await?
            .into_owned()
            .issues
            .is_empty()
    );
    owner
        .mutate_board(serde_json::from_value(json!({"boardId":destination,"grant":{
            "id":"destination-reader","pattern":"eng","grantee":{"everyone":{}},"permissions":["PERMISSION_READ"]
        }}))?)
        .await?;
    let visible = reader.get_issue(source_issue).await?.into_owned();
    assert_eq!(visible.id, before.id);
    assert_eq!(visible.tenant_type_name.as_deref(), Some("Incident"));
    assert_eq!(visible.tenant_field_names[ESTIMATE_ID], "Effort");
    assert_eq!(visible.tenant_fields[ESTIMATE_ID], before.tenant_fields[ESTIMATE_ID]);
    assert_eq!(visible.pinned_tenant_field_ids, [ESTIMATE_ID]);
    let hits = reader.discover_issues(filter).await?.into_owned().issues;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].board_id, destination);
    assert_eq!(hits[0].issue.as_option().unwrap().id, before.id);
    Ok(())
}

#[tokio::test]
async fn tenant_catalog_ids_are_checked_in_search_and_saved_views() -> Result<()> {
    let broker = common::Server::start().await;
    let (endpoint, auth, server) = serve(&broker).await?;
    let owner = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    let board = board_client::new_board_id();
    owner
        .mutate_board(serde_json::from_value(json!({"boardId":board,"createName":"Catalog"}))?)
        .await?;
    let save = |filter, field: &str| {
        serde_json::from_value::<api::SaveIssueViewRequest>(json!({
            "boardId":board, "scope":"personal", "viewId":"catalog", "name":"Catalog", "layout":"board", "filter":filter,
            "presentation":{"multiSelectSwimlane":{"tenantFieldId":field}}
        }))
    };
    for filter in [
        json!({"tenantTypeId":"def_invalid"}),
        json!({"tenantFields":{"priority":{"text":"value"}}}),
        json!({"tenantFields":{PRIORITY_ID:{"singleSelect":"p0"}}}),
        json!({"tenantFields":{PRIORITY_ID:{"multiSelect":{"values":[HIGH_PRIORITY_ID, BUG_ID]}}}}),
    ] {
        let request = serde_json::from_value(json!({"filter":filter}))?;
        assert_eq!(
            owner.discover_issues(request).await.unwrap_err().code,
            ErrorCode::InvalidArgument
        );
        assert_eq!(
            owner
                .save_issue_view(save(filter, PRIORITY_ID)?)
                .await
                .unwrap_err()
                .code,
            ErrorCode::InvalidArgument
        );
    }
    assert_eq!(
        owner
            .save_issue_view(save(json!({}), "def_invalid")?)
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidArgument
    );
    owner
        .save_issue_view(save(
            json!({"tenantTypeId":BUG_ID, "tenantFields":{PRIORITY_ID:{"singleSelect":HIGH_PRIORITY_ID}}}),
            PRIORITY_ID,
        )?)
        .await?;
    server.abort();
    Ok(())
}
