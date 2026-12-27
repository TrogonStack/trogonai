use super::api;
use anyhow::Result;
use board_client::BoardClient;
use connectrpc::ErrorCode;
use serde_json::{Value, json};

const AREAS_ID: &str = "def_00000000000000000000000005";
const ALPHA_ID: &str = "opt_00000000000000000000000001";
const BETA_ID: &str = "opt_00000000000000000000000002";
const GAMMA_ID: &str = "opt_00000000000000000000000003";
const ABSENT_ID: &str = "opt_00000000000000000000000004";

pub(super) async fn multi_select_membership(
    owner: &BoardClient,
    reader: &BoardClient,
    source: &str,
    dest: &str,
) -> Result<()> {
    let choices = |beta_retired, include_alpha| {
        let mut opts = vec![
            json!({"id":BETA_ID,"name":"Beta","color":"001100","retired":beta_retired}),
            json!({"id":GAMMA_ID,"name":"Gamma","color":"110000"}),
        ];
        if include_alpha {
            opts.push(json!({"id":ALPHA_ID,"name":"Alpha","color":"000011"}));
        }
        opts
    };
    let save = |revision, kind: &str, options: Vec<Value>, retired| api::SaveTenantIssueDefinitionRequest {
        id: AREAS_ID.into(),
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
    let created = owner.create_issue(serde_json::from_value(json!({"boardId":source,"channel":"eng","title":"Membership","tenantFields":{AREAS_ID:{"singleSelect":ALPHA_ID}}}))?).await?.into_owned();
    let get = |board: &str| api::GetIssueRequest {
        board_id: board.into(),
        issue_id: created.id.clone(),
        ..Default::default()
    };
    let patch = |board: &str, ids: &[&str]| {
        serde_json::from_value::<api::UpdateIssueRequest>(json!({
            "boardId":board,"issueId":created.id,"patch":{"tenantFields":{AREAS_ID:{"multiSelect":{"values":ids}}}}
        }))
        .unwrap()
    };
    owner
        .save_tenant_issue_definition(save(1, "multiSelect", choices(false, true), false))
        .await?;
    let migrated = reader.get_issue(get(source)).await?.into_owned();
    assert_eq!(
        serde_json::to_value(&migrated.tenant_fields[AREAS_ID])?["multiSelect"]["values"],
        json!([ALPHA_ID])
    );
    assert_eq!(
        owner.update_issue(patch(source, &[ABSENT_ID])).await.unwrap_err().code,
        ErrorCode::InvalidArgument
    );
    let selected = owner
        .update_issue(patch(source, &[ALPHA_ID, BETA_ID, BETA_ID]))
        .await?
        .into_owned();
    let options = &selected.tenant_selected_options[AREAS_ID].options;
    assert_eq!(
        options.iter().map(|o| o.id.as_str()).collect::<Vec<_>>(),
        [BETA_ID, ALPHA_ID]
    );
    let search = |ids: &[&str]| {
        serde_json::from_value::<api::DiscoverIssuesRequest>(
            json!({"filter":{"tenantFields":{AREAS_ID:{"multiSelect":{"values":ids}}}}}),
        )
        .unwrap()
    };
    assert_eq!(
        reader
            .discover_issues(search(&[BETA_ID]))
            .await?
            .into_owned()
            .issues
            .len(),
        1
    );
    assert!(
        reader
            .discover_issues(search(&[BETA_ID, GAMMA_ID]))
            .await?
            .into_owned()
            .issues
            .is_empty()
    );
    owner
        .save_tenant_issue_definition(save(2, "multiSelect", choices(true, true), false))
        .await?;
    let kept = owner
        .update_issue(patch(source, &[BETA_ID, GAMMA_ID]))
        .await?
        .into_owned();
    assert!(kept.tenant_selected_options[AREAS_ID].options[0].retired);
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
            .contains_key(AREAS_ID)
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
        serde_json::to_value(&revived.tenant_fields[AREAS_ID])?["multiSelect"]["values"],
        json!([BETA_ID, GAMMA_ID])
    );
    owner.update_issue(patch(dest, &[GAMMA_ID])).await?;
    assert_eq!(
        owner
            .update_issue(patch(dest, &[GAMMA_ID, BETA_ID]))
            .await
            .unwrap_err()
            .code,
        ErrorCode::InvalidArgument
    );
    owner
        .save_tenant_issue_definition(save(5, "multiSelect", choices(false, true), false))
        .await?;
    owner.update_issue(patch(dest, &[ALPHA_ID, BETA_ID])).await?;
    owner
        .save_tenant_issue_definition(save(6, "multiSelect", choices(false, false), false))
        .await?;
    let reduced = owner.get_issue(get(dest)).await?.into_owned();
    assert_eq!(
        serde_json::to_value(&reduced.tenant_fields[AREAS_ID])?["multiSelect"]["values"],
        json!([BETA_ID])
    );
    let cleared = owner
        .update_issue(serde_json::from_value(
            json!({"boardId":dest,"issueId":created.id,"patch":{"clearTenantFields":[AREAS_ID]}}),
        )?)
        .await?
        .into_owned();
    assert!(!cleared.tenant_fields.contains_key(AREAS_ID));
    assert!(
        owner
            .discover_issues(search(&[BETA_ID]))
            .await?
            .into_owned()
            .issues
            .is_empty()
    );
    Ok(())
}
