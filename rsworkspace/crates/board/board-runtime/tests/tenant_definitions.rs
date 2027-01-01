#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;
use anyhow::Result;
use board_domain::tenant_definitions::constants::{BUG_ID, EFFORT_ID, FEATURE_ID, PRIORITY_ID, TARGET_DATE_ID};
use board_domain::{
    board::{AccessContext, BoardAction, Grant, Grantee, Permission, Principal},
    issue::{FieldValue, IssueChange, IssueError, NewIssue},
    tenant_definitions::{Assignments, Catalog, Definition, DefinitionKind, FieldKind, OptionDefinition, Visibility},
};
use board_runtime::{Store, access::Caller};
use std::time::Duration;
use trogon_decider_runtime::snapshot::{EncodedSnapshot, decode_snapshot};
use trogon_decider_runtime::{EventData, EventDecode};
use trogonai_board_coordination_proto::tenants::{state_v1, v1};
const PROBLEM_ID: &str = "def_00000000000000000000000001";
const IMPACT_ID: &str = "def_00000000000000000000000002";
const P1_ID: &str = "opt_00000000000000000000000003";
const P2_ID: &str = "opt_00000000000000000000000004";
const FIRST: &str = "brd_01jd0000000000000000000001";
const SECOND: &str = "brd_01jd0000000000000000000002";
const DEFINITIONS_SUBJECT: &str = "trogonai.board.v1.events.tenant.issue_definitions.catalog";
const STARTER_INITIALIZED_EVENT: &str = "trogonai.board.tenants.v1.StarterInitialized";

#[tokio::test]
async fn existing_tenant_keeps_custom_retired_and_deleted_definitions_during_onboarding() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let admin = caller("owner", true);
    let reader = caller("reader", false);
    assert!(store.initialize_tenant_issue_definitions(&reader).await.is_err());
    let mut delegated = admin.clone();
    delegated.access.delegated_cap = Some(admin.access.role_cap.clone());
    assert!(store.initialize_tenant_issue_definitions(&delegated).await.is_err());
    for item in [
        kind(),
        field(),
        Definition {
            id: EFFORT_ID.into(),
            name: "Old effort".into(),
            retired: true,
            ..field()
        },
        Definition {
            id: TARGET_DATE_ID.into(),
            name: "Historical target".into(),
            ..field()
        },
    ] {
        let id = item.id.clone();
        store.change_tenant_issue_definition(&admin, &id, 0, Some(item)).await?;
    }
    store
        .change_tenant_issue_definition(&admin, TARGET_DATE_ID, 1, None)
        .await?;
    let stream = broker.jetstream().await.get_stream("BOARD_EVENTS").await?;
    let before = stream.get_info().await?.state.last_sequence;
    let (one, two) = tokio::join!(
        store.provision_starter_definitions(),
        store.initialize_tenant_issue_definitions(&admin)
    );
    one?;
    two?;
    assert_eq!(stream.get_info().await?.state.last_sequence, before + 4);
    let raw = stream.get_last_raw_message_by_subject(DEFINITIONS_SUBJECT).await?;
    assert_eq!(
        raw.headers
            .get(trogon_decider_nats::TROGON_EVENT_TYPE)
            .unwrap()
            .as_str(),
        STARTER_INITIALIZED_EVENT
    );
    let all = store.list_tenant_issue_definitions(&admin, true).await?;
    assert!(
        all.iter()
            .all(|d| !matches!(d.id.as_str(), BUG_ID | PRIORITY_ID | TARGET_DATE_ID))
    );
    let impact = all.iter().find(|d| d.id == IMPACT_ID).unwrap();
    let mut expected = field();
    expected.revision = 1;
    assert_eq!(impact, &expected);
    assert!(all.iter().any(|d| d.id == EFFORT_ID && d.retired && d.revision == 1));
    let mut custom = impact.clone();
    custom.name = "Urgency".into();
    store
        .change_tenant_issue_definition(&admin, IMPACT_ID, 1, Some(custom))
        .await?;
    store
        .change_tenant_issue_definition(&admin, FEATURE_ID, 1, None)
        .await?;
    let reopened = Store::open(broker.jetstream().await).await?;
    let head = stream.get_info().await?.state.last_sequence;
    reopened.provision_starter_definitions().await?;
    assert_eq!(stream.get_info().await?.state.last_sequence, head);
    let after = reopened.list_tenant_issue_definitions(&admin, true).await?;
    assert!(
        after
            .iter()
            .all(|d| !matches!(d.id.as_str(), PRIORITY_ID | FEATURE_ID | TARGET_DATE_ID))
    );
    assert!(after.iter().any(|d| d.name == "Urgency" && d.revision == 2));
    Ok(())
}

#[tokio::test]
async fn initializer_writes_the_marker_when_every_starter_definition_already_exists() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let admin = caller("admin", true);

    for event in Catalog::default().starter_definitions()? {
        let definition = event.definition.unwrap();
        let id = definition.id.clone();
        store
            .change_tenant_issue_definition(&admin, &id, 0, Some(definition))
            .await?;
    }

    let stream = broker.jetstream().await.get_stream("BOARD_EVENTS").await?;
    let before = stream.get_info().await?.state.last_sequence;
    store.provision_starter_definitions().await?;
    assert_eq!(stream.get_info().await?.state.last_sequence, before + 1);
    let raw = stream.get_last_raw_message_by_subject(DEFINITIONS_SUBJECT).await?;
    assert_eq!(
        raw.headers
            .get(trogon_decider_nats::TROGON_EVENT_TYPE)
            .unwrap()
            .as_str(),
        STARTER_INITIALIZED_EVENT
    );
    Ok(())
}

#[tokio::test]
async fn concurrent_initializers_share_one_marker_on_the_definition_subject() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let mut initializers = Vec::new();
    for _ in 0..8 {
        let store = store.clone();
        initializers.push(tokio::spawn(async move { store.provision_starter_definitions().await }));
    }
    for initializer in initializers {
        initializer.await??;
    }

    let stream = broker.jetstream().await.get_stream("BOARD_EVENTS").await?;
    let raw = stream.get_last_raw_message_by_subject(DEFINITIONS_SUBJECT).await?;
    assert_eq!(
        raw.headers
            .get(trogon_decider_nats::TROGON_EVENT_TYPE)
            .unwrap()
            .as_str(),
        STARTER_INITIALIZED_EVENT
    );
    let head = stream.get_info().await?.state.last_sequence;
    assert_eq!(head, 8);
    store.provision_starter_definitions().await?;
    assert_eq!(stream.get_info().await?.state.last_sequence, head);
    Ok(())
}

fn caller(id: &str, admin: bool) -> Caller {
    let mut caps = std::collections::BTreeSet::from([Permission::Read, Permission::Post]);
    if admin {
        caps.insert(Permission::Manage);
    }
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person(id.to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: caps,
            delegated_cap: None,
        },
        profile: None,
        profile_details: None,
        credential_until: None,
        can_create_board: admin,
    }
}
fn kind() -> Definition {
    Definition {
        id: PROBLEM_ID.into(),
        name: "Bug".into(),
        description: String::new(),
        revision: 0,
        retired: false,
        kind: DefinitionKind::IssueType { color: "ff0000".into() },
    }
}
fn field() -> Definition {
    Definition {
        id: IMPACT_ID.into(),
        name: "Priority".into(),
        description: "Tenant priority".into(),
        revision: 0,
        retired: false,
        kind: DefinitionKind::Field {
            kind: FieldKind::SingleSelect(vec![
                OptionDefinition {
                    id: P1_ID.into(),
                    name: "High".into(),
                    description: "Respond first".into(),
                    color: "ff9900".into(),
                    retired: false,
                },
                OptionDefinition {
                    id: P2_ID.into(),
                    name: "Normal".into(),
                    description: String::new(),
                    color: "00ff00".into(),
                    retired: false,
                },
            ]),
            visibility: Visibility::Restricted,
            pinned_types: [PROBLEM_ID.into()].into(),
            pin_untyped: true,
        },
    }
}
fn issue() -> NewIssue {
    NewIssue {
        channel: "eng".parse().unwrap(),
        title: "Example".into(),
        body: String::new(),
        status: Default::default(),
        assignees: Default::default(),
        labels: Default::default(),
        issue_type: None,
        milestone: None,
        fields: [("Priority".into(), FieldValue::Text("local".into()))].into(),
        tenant: Assignments {
            issue_type: Some(PROBLEM_ID.into()),
            fields: [(IMPACT_ID.into(), FieldValue::SingleSelect(P1_ID.into()))].into(),
            ..Default::default()
        },
    }
}
#[tokio::test]
async fn shared_identity_lifecycle_projects_to_existing_and_new_boards_without_rebinding_local_names() -> Result<()> {
    let broker = common::Server::start_restartable().await;
    let store = Store::open(broker.jetstream().await).await?;
    let admin = caller("admin", true);
    let reader = caller("reader", false);
    let mut delegated = admin.clone();
    delegated.access.delegated_cap = Some([Permission::Read, Permission::Manage].into());
    assert!(
        store
            .change_tenant_issue_definition(&delegated, PROBLEM_ID, 0, Some(kind()))
            .await
            .is_err()
    );
    assert!(store.list_tenant_issue_definitions(&delegated, true).await.is_err());
    store
        .mutate_board(
            FIRST,
            &admin,
            BoardAction::Create {
                name: "Existing".into(),
            },
        )
        .await?;
    assert!(
        store
            .change_tenant_issue_definition(&reader, PROBLEM_ID, 0, Some(kind()))
            .await
            .is_err()
    );
    store
        .change_tenant_issue_definition(&admin, PROBLEM_ID, 0, Some(kind()))
        .await?;
    store
        .change_tenant_issue_definition(&admin, IMPACT_ID, 0, Some(field()))
        .await?;
    store
        .mutate_board(SECOND, &admin, BoardAction::Create { name: "New".into() })
        .await?;
    let local_only = NewIssue {
        tenant: Default::default(),
        issue_type: Some("Bug".into()),
        ..issue()
    };
    let old = store.create_issue(FIRST, &admin, local_only, None).await?;
    let mut items = Vec::new();
    for board in [FIRST, SECOND] {
        store
            .mutate_board(
                board,
                &admin,
                BoardAction::Grant(Grant {
                    id: "reader".into(),
                    pattern: "*".to_owned().try_into()?,
                    grantee: Grantee::Everyone,
                    permissions: [Permission::Read].into(),
                }),
            )
            .await?;
        let created = store.create_issue(board, &admin, issue(), Some("file")).await?;
        assert_eq!(created.data.tenant.type_name.as_deref(), Some("Bug"));
        assert_eq!(created.data.tenant.pinned_fields, [IMPACT_ID.into()].into());
        let visible = store.get_issue(board, &reader, &created.id).await?;
        assert_eq!(visible.data.tenant.option_names[IMPACT_ID], "High");
        items.push((board, created.id));
    }
    let mut bug = kind();
    bug.name = "Incident".into();
    let (a, b) = tokio::join!(
        store.change_tenant_issue_definition(&admin, PROBLEM_ID, 1, Some(bug.clone())),
        store.change_tenant_issue_definition(&admin, PROBLEM_ID, 1, Some(bug.clone()))
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let mut priority = field();
    priority.name = "Urgency".into();
    if let DefinitionKind::Field {
        kind: FieldKind::SingleSelect(opts),
        ..
    } = &mut priority.kind
    {
        opts[0].name = "Immediate".into();
        opts[0].color = "aa0000".into();
    }
    store
        .change_tenant_issue_definition(&admin, IMPACT_ID, 1, Some(priority.clone()))
        .await?;
    for (board, id) in &items {
        let item = store.get_issue(board, &reader, id).await?;
        assert_eq!(item.data.tenant.type_name.as_deref(), Some("Incident"));
        assert_eq!(item.data.tenant.field_names[IMPACT_ID], "Urgency");
        assert_eq!(item.data.tenant.option_names[IMPACT_ID], "Immediate");
        assert_eq!(item.data.fields["Priority"], FieldValue::Text("local".into()));
    }
    bug.retired = true;
    store
        .change_tenant_issue_definition(&admin, PROBLEM_ID, 2, Some(bug.clone()))
        .await?;
    for (board, id) in &items {
        assert!(
            store
                .get_issue(board, &reader, id)
                .await?
                .data
                .tenant
                .issue_type
                .is_none()
        );
        assert!(
            store
                .update_issue(
                    board,
                    &admin,
                    id,
                    None,
                    vec![IssueChange::TenantType(Some(PROBLEM_ID.into()))],
                    None
                )
                .await
                .is_err()
        );
        store
            .update_issue(board, &admin, id, None, vec![IssueChange::Title("Edited".into())], None)
            .await?;
    }
    bug.retired = false;
    store
        .change_tenant_issue_definition(&admin, PROBLEM_ID, 3, Some(bug))
        .await?;
    priority.retired = true;
    store
        .change_tenant_issue_definition(&admin, IMPACT_ID, 2, Some(priority.clone()))
        .await?;
    let (board, id) = &items[0];
    assert!(store.get_issue(board, &reader, id).await?.data.tenant.fields.is_empty());
    priority.retired = false;
    store
        .change_tenant_issue_definition(&admin, IMPACT_ID, 3, Some(priority.clone()))
        .await?;
    drop(store);
    let broker = broker.restart().await;
    let store = Store::open(broker.jetstream().await).await?;
    for (board, id) in &items {
        let issue = store.get_issue(board, &reader, id).await?;
        assert_eq!(issue.data.tenant.issue_type.as_deref(), Some(PROBLEM_ID));
        assert_eq!(issue.data.tenant.option_names[IMPACT_ID], "Immediate");
    }
    if let DefinitionKind::Field {
        kind: FieldKind::SingleSelect(opts),
        ..
    } = &mut priority.kind
    {
        opts.remove(0);
    }
    store
        .change_tenant_issue_definition(&admin, IMPACT_ID, 4, Some(priority))
        .await?;
    assert!(store.get_issue(board, &reader, id).await?.data.tenant.fields.is_empty());
    assert!(
        store
            .change_tenant_issue_definition(&admin, IMPACT_ID, 5, Some(field()))
            .await
            .is_err()
    );
    store
        .change_tenant_issue_definition(&admin, PROBLEM_ID, 4, None)
        .await?;
    let definitions = store.list_tenant_issue_definitions(&admin, true).await?;
    assert_eq!(definitions[0].revision, 6);
    assert!(matches!(&definitions[0].kind,DefinitionKind::Field{pinned_types,..} if pinned_types.is_empty()));
    store.change_tenant_issue_definition(&admin, IMPACT_ID, 6, None).await?;
    assert!(
        store
            .change_tenant_issue_definition(&admin, PROBLEM_ID, 5, Some(kind()))
            .await
            .unwrap_err()
            .is::<IssueError>()
    );
    for (board, id) in &items {
        assert!(store.get_issue(board, &reader, id).await?.data.tenant.empty());
    }
    assert_eq!(
        store
            .get_issue(FIRST, &reader, &old.id)
            .await?
            .data
            .issue_type
            .as_deref(),
        Some("Bug")
    );
    Ok(())
}

#[tokio::test]
async fn tenant_definition_events_use_the_protobuf_contract() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let admin = caller("admin", true);

    store
        .change_tenant_issue_definition(&admin, PROBLEM_ID, 0, Some(kind()))
        .await?;

    let stream = broker.jetstream().await.get_stream("BOARD_EVENTS").await?;
    let raw = stream
        .get_last_raw_message_by_subject("trogonai.board.v1.events.tenant.issue_definitions.catalog")
        .await?;
    let event_type = raw
        .headers
        .get(trogon_decider_nats::TROGON_EVENT_TYPE)
        .unwrap()
        .as_str();
    assert_eq!(event_type, "trogonai.board.tenants.v1.DefinitionChanged");
    assert_ne!(raw.payload.first(), Some(&b'{'));

    let event = v1::TenantDefinitionsEvent::decode(EventData::new(event_type, &raw.payload))?
        .into_decoded()
        .unwrap();
    assert_eq!(event.kind(), "tenant.issue_definition_changed");
    Ok(())
}

#[tokio::test]
async fn tenant_projection_snapshot_round_trips_generated_state() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let admin = caller("admin", true);

    for i in 0..40 {
        let definition = Definition {
            id: format!("def_{i:026}"),
            name: format!("Type {i}"),
            description: String::new(),
            revision: 0,
            retired: false,
            kind: DefinitionKind::IssueType { color: "ff0000".into() },
        };
        let id = definition.id.clone();
        store
            .change_tenant_issue_definition(&admin, &id, 0, Some(definition))
            .await?;
    }

    let expected = store.list_tenant_issue_definitions(&admin, true).await?;
    assert_eq!(expected.len(), 40);
    let reopened = Store::open(broker.jetstream().await).await?;
    assert_eq!(reopened.list_tenant_issue_definitions(&admin, true).await?, expected);
    Ok(())
}

#[tokio::test]
async fn tenant_decider_snapshot_uses_the_protobuf_state_codec() -> Result<()> {
    let broker = common::Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let admin = caller("admin", true);

    store.provision_starter_definitions().await?;
    for i in 0..70 {
        let definition = Definition {
            id: format!("def_{i:026}"),
            name: format!("Type {i}"),
            description: String::new(),
            revision: 0,
            retired: false,
            kind: DefinitionKind::IssueType { color: "ff0000".into() },
        };
        let id = definition.id.clone();
        store
            .change_tenant_issue_definition(&admin, &id, 0, Some(definition))
            .await?;
    }

    let bucket = broker.jetstream().await.get_key_value("board-snapshots").await?;
    let key =
        "snapshots.data.trogonai.board.tenants.state.v1.TenantDefinitionsStateSnapshot.tenant.issue_definitions.v1";
    let data = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Some(data) = bucket.get(key).await? {
                return Ok::<_, async_nats::jetstream::kv::EntryError>(data);
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await??;
    let snapshot = decode_snapshot::<state_v1::TenantDefinitionsStateSnapshot>(EncodedSnapshot::from_bytes(&data)?)?;

    assert!(snapshot.payload.entries.len() >= 64);
    assert!(snapshot.payload.starter_initialized);
    assert_eq!(snapshot.position.as_u64(), snapshot.payload.entries.len() as u64 + 1);

    let stream = broker.jetstream().await.get_stream("BOARD_EVENTS").await?;
    let head = stream.get_info().await?.state.last_sequence;
    let reopened = Store::open(broker.jetstream().await).await?;
    reopened.provision_starter_definitions().await?;
    assert_eq!(stream.get_info().await?.state.last_sequence, head);
    Ok(())
}
