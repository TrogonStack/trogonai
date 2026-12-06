use super::api;
use anyhow::Result;
use board_client::BoardClient;
use connectrpc::ErrorCode;
use serde_json::{Value, json};

pub(super) async fn multi_select_membership(
    owner: &BoardClient,
    reader: &BoardClient,
    source: &str,
    dest: &str,
) -> Result<()> {
    let choices = |beta_retired, include_alpha| {
        let mut opts = vec![
            json!({"id":"beta","name":"Beta","color":"001100","retired":beta_retired}),
            json!({"id":"gamma","name":"Gamma","color":"110000"}),
        ];
        if include_alpha {
            opts.push(json!({"id":"alpha","name":"Alpha","color":"000011"}));
        }
        opts
    };
    let save = |revision, kind: &str, options: Vec<Value>, retired| api::SaveTenantIssueDefinitionRequest {
        id: "areas".into(),
        if_revision: revision,
        definition: Some(
            serde_json::from_value(json!({"name":"Areas","retired":retired,"field":{kind:{"options":options}}}))
                .unwrap(),
        )
        .into(),
        ..Default::default()
    };
    owner
        .save_tenant_issue_definition(save(0, "singleSelect", choices(false, true), false))
        .await?;
    let created = owner.create_issue(serde_json::from_value(json!({"boardId":source,"channel":"eng","title":"Membership","tenantFields":{"areas":{"singleSelect":"alpha"}}}))?).await?.into_owned();
    let get = |board: &str| api::GetIssueRequest {
        board_id: board.into(),
        issue_id: created.id.clone(),
        ..Default::default()
    };
    let patch = |board: &str, ids: &[&str]| {
        serde_json::from_value::<api::UpdateIssueRequest>(json!({
            "boardId":board,"issueId":created.id,"patch":{"tenantFields":{"areas":{"multiSelect":{"values":ids}}}}
        }))
        .unwrap()
    };
    owner
        .save_tenant_issue_definition(save(1, "multiSelect", choices(false, true), false))
        .await?;
    let migrated = reader.get_issue(get(source)).await?.into_owned();
    assert_eq!(
        serde_json::to_value(&migrated.tenant_fields["areas"])?["multiSelect"]["values"],
        json!(["alpha"])
    );
    assert_eq!(
        owner.update_issue(patch(source, &["absent"])).await.unwrap_err().code,
        ErrorCode::InvalidArgument
    );
    let selected = owner
        .update_issue(patch(source, &["alpha", "beta", "beta"]))
        .await?
        .into_owned();
    let options = &selected.tenant_selected_options["areas"].options;
    assert_eq!(
        options.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(),
        ["beta", "alpha"]
    );
    let search = |ids: &[&str]| {
        serde_json::from_value::<api::DiscoverIssuesRequest>(
            json!({"filter":{"tenantFields":{"areas":{"multiSelect":{"values":ids}}}}}),
        )
        .unwrap()
    };
    assert_eq!(
        reader
            .discover_issues(search(&["beta"]))
            .await?
            .into_owned()
            .issues
            .len(),
        1
    );
    assert!(
        reader
            .discover_issues(search(&["beta", "gamma"]))
            .await?
            .into_owned()
            .issues
            .is_empty()
    );
    owner
        .save_tenant_issue_definition(save(2, "multiSelect", choices(true, true), false))
        .await?;
    let kept = owner
        .update_issue(patch(source, &["beta", "gamma"]))
        .await?
        .into_owned();
    assert!(kept.tenant_selected_options["areas"].options[0].retired);
    owner
        .save_tenant_issue_definition(save(3, "multiSelect", choices(true, true), true))
        .await?;
    owner.transfer_issue(serde_json::from_value(json!({"boardId":source,"issueId":created.id,"destinationBoardId":dest,"idempotencyKey":"move-multiselect"}))?).await?;
    assert!(
        !owner
            .get_issue(get(dest))
            .await?
            .into_owned()
            .tenant_fields
            .contains_key("areas")
    );
    assert_eq!(
        reader.get_issue(get(source)).await.unwrap_err().code,
        ErrorCode::NotFound
    );
    owner
        .save_tenant_issue_definition(save(4, "multiSelect", choices(true, true), false))
        .await?;
    let revived = owner.get_issue(get(dest)).await?.into_owned();
    assert_eq!(
        serde_json::to_value(&revived.tenant_fields["areas"])?["multiSelect"]["values"],
        json!(["beta", "gamma"])
    );
    owner.update_issue(patch(dest, &["gamma"])).await?;
    assert_eq!(
        owner
            .update_issue(patch(dest, &["gamma", "beta"]))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidArgument
    );
    owner
        .save_tenant_issue_definition(save(5, "multiSelect", choices(false, true), false))
        .await?;
    owner.update_issue(patch(dest, &["alpha", "beta"])).await?;
    owner
        .save_tenant_issue_definition(save(6, "multiSelect", choices(false, false), false))
        .await?;
    let reduced = owner.get_issue(get(dest)).await?.into_owned();
    assert_eq!(
        serde_json::to_value(&reduced.tenant_fields["areas"])?["multiSelect"]["values"],
        json!(["beta"])
    );
    let cleared = owner
        .update_issue(serde_json::from_value(
            json!({"boardId":dest,"issueId":created.id,"patch":{"clearTenantFields":["areas"]}}),
        )?)
        .await?
        .into_owned();
    assert!(!cleared.tenant_fields.contains_key("areas"));
    assert!(
        owner
            .discover_issues(search(&["beta"]))
            .await?
            .into_owned()
            .issues
            .is_empty()
    );
    Ok(())
}
