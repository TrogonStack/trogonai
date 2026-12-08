use super::*;
use crate::access::Caller;
use crate::test_support::Server;
use board_domain::board::{AccessContext, Principal};
use board_domain::tenant_definitions::DefinitionKind;
use trogon_decider_runtime::{SnapshotPayloadEncode, SnapshotType, StreamPosition, snapshot::EncodedSnapshot};
use trogonai_proto::tenants::state_v1;

fn admin() -> Caller {
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person("admin".to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: [Permission::Read, Permission::Post, Permission::Manage].into(),
            delegated_cap: None,
        },
        profile: None,
        profile_details: None,
        credential_until: None,
        can_create_board: true,
    }
}

fn definition(name: &str) -> Definition {
    Definition {
        id: "problem".into(),
        name: name.into(),
        description: String::new(),
        revision: 0,
        retired: false,
        kind: DefinitionKind::IssueType { color: "ff0000".into() },
    }
}

#[tokio::test]
async fn tenant_reads_are_pinned_to_the_requested_head() -> Result<()> {
    let broker = Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let admin = admin();

    store
        .change_tenant_issue_definition(&admin, "problem", 0, Some(definition("Bug")))
        .await?;
    let first_head = store.stream.get_info().await?.state.last_sequence;
    store
        .change_tenant_issue_definition(&admin, "problem", 1, Some(definition("Incident")))
        .await?;

    let at_first = store.tenant_definitions_at(first_head).await?;
    assert_eq!(at_first.entries["problem"].name, "Bug");
    assert_eq!(store.tenant_definitions().await?.entries["problem"].name, "Incident");
    Ok(())
}

fn identified(id: &str, name: &str) -> Definition {
    Definition {
        id: id.into(),
        name: name.into(),
        description: String::new(),
        revision: 0,
        retired: false,
        kind: DefinitionKind::IssueType { color: "ff0000".into() },
    }
}

fn snapshot_key() -> Result<String> {
    Ok(trogon_decider_nats::snapshot_key::<
        state_v1::TenantDefinitionsStateSnapshot,
    >(TENANT_DEFINITIONS_STREAM_ID)?)
}

async fn put_snapshot(
    bucket: &async_nats::jetstream::kv::Store,
    position: u64,
    state: &TenantDefinitionsState,
) -> Result<()> {
    let snapshot_type = state_v1::TenantDefinitionsStateSnapshot::snapshot_type()?;
    let payload = SnapshotPayloadEncode::encode(&state.0)?;
    let bytes =
        EncodedSnapshot::new(snapshot_type.as_str(), StreamPosition::try_new(position)?, payload).into_bytes()?;
    bucket.put(snapshot_key()?, bytes.into()).await?;
    Ok(())
}

#[tokio::test]
async fn tenant_reads_do_not_write_the_retired_json_projection() -> Result<()> {
    let broker = Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let admin = admin();

    for i in 0..40 {
        let definition = identified(&format!("type-{i}"), &format!("Type {i}"));
        let id = definition.id.clone();
        store
            .change_tenant_issue_definition(&admin, &id, 0, Some(definition))
            .await?;
    }

    let bucket = broker.jetstream().await.get_key_value("board-snapshots").await?;
    let _ = bucket.delete("tenant.issue_definitions.v1").await;
    store.tenant_definitions().await?;
    assert!(bucket.get("tenant.issue_definitions.v1").await?.is_none());
    Ok(())
}

#[tokio::test]
async fn tenant_history_ignores_the_retired_json_projection() -> Result<()> {
    let broker = Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let admin = admin();

    store
        .change_tenant_issue_definition(&admin, "problem", 0, Some(definition("Bug")))
        .await?;
    let first_head = store.stream.get_info().await?.state.last_sequence;
    store
        .change_tenant_issue_definition(&admin, "problem", 1, Some(definition("Incident")))
        .await?;

    let mut poisoned = Catalog::default();
    poisoned.entries.insert("problem".into(), definition("Poisoned"));
    let poisoned = TenantDefinitionsState::from_catalog(&poisoned);
    let bytes = serde_json::to_vec(&serde_json::json!({
        "cursor": first_head,
        "state": poisoned,
    }))?;
    let bucket = broker.jetstream().await.get_key_value("board-snapshots").await?;
    bucket.put("tenant.issue_definitions.v1", bytes.into()).await?;

    let at_first = store.tenant_definitions_at(first_head).await?;
    assert_eq!(at_first.entries["problem"].name, "Bug");
    Ok(())
}

#[tokio::test]
async fn tenant_reads_reuse_the_decider_command_snapshot() -> Result<()> {
    let broker = Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let admin = admin();

    store
        .change_tenant_issue_definition(&admin, "problem", 0, Some(definition("Bug")))
        .await?;
    let head = store.stream.get_info().await?.state.last_sequence;
    let mut ghost = Catalog::default();
    ghost.entries.insert("ghost".into(), identified("ghost", "Ghost"));
    let snapshot = TenantDefinitionsState::from_catalog(&ghost);
    let bucket = broker.jetstream().await.get_key_value("board-snapshots").await?;
    put_snapshot(&bucket, head, &snapshot).await?;

    let at_head = store.tenant_definitions_at(head).await?;
    assert_eq!(at_head.entries["ghost"].name, "Ghost");
    Ok(())
}

#[tokio::test]
async fn tenant_history_replays_for_missing_corrupt_and_ahead_snapshots() -> Result<()> {
    let broker = Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let admin = admin();
    let bucket = broker.jetstream().await.get_key_value("board-snapshots").await?;

    store.provision_starter_definitions().await?;
    store
        .change_tenant_issue_definition(
            &admin,
            "custom-problem",
            0,
            Some(identified("custom-problem", "Custom Bug")),
        )
        .await?;
    let created_head = store.stream.get_info().await?.state.last_sequence;
    store
        .change_tenant_issue_definition(
            &admin,
            "custom-problem",
            1,
            Some(identified("custom-problem", "Custom Incident")),
        )
        .await?;
    store
        .change_tenant_issue_definition(&admin, "custom-problem", 2, None)
        .await?;
    let deleted_head = store.stream.get_info().await?.state.last_sequence;

    let _ = bucket.delete(snapshot_key()?).await;
    let at_created = store.tenant_definitions_at(created_head).await?;
    assert_eq!(at_created.entries["custom-problem"].name, "Custom Bug");

    bucket.put(snapshot_key()?, b"not a snapshot".to_vec().into()).await?;
    let at_created = store.tenant_definitions_at(created_head).await?;
    assert_eq!(at_created.entries["custom-problem"].name, "Custom Bug");

    put_snapshot(&bucket, created_head + 100, &TenantDefinitionsState::default()).await?;
    let at_created = store.tenant_definitions_at(created_head).await?;
    assert_eq!(at_created.entries["custom-problem"].name, "Custom Bug");

    let at_deleted = store.tenant_state_at(deleted_head).await?;
    assert!(at_deleted.starter_initialized());
    assert!(!at_deleted.catalog()?.entries.contains_key("custom-problem"));
    assert_eq!(
        at_deleted
            .0
            .revisions
            .iter()
            .find(|entry| entry.id == "custom-problem")
            .map(|entry| entry.revision),
        Some(3)
    );
    Ok(())
}

#[tokio::test]
async fn tenant_reads_and_commands_replay_a_snapshot_with_an_invalid_definition() -> Result<()> {
    let broker = Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let admin = admin();
    store
        .change_tenant_issue_definition(&admin, "problem", 0, Some(definition("Bug")))
        .await?;
    let head = store.stream.get_info().await?.state.last_sequence;
    let bucket = broker.jetstream().await.get_key_value("board-snapshots").await?;
    let malformed = TenantDefinitionsState(state_v1::TenantDefinitionsStateSnapshot {
        entries: vec![state_v1::DefinitionEntry {
            id: "broken".into(),
            definition: v1::Definition::default().into(),
        }],
        ..Default::default()
    });
    put_snapshot(&bucket, head, &malformed).await?;
    assert_eq!(store.tenant_definitions_at(head).await?.entries["problem"].name, "Bug");
    put_snapshot(&bucket, head, &malformed).await?;
    let change = store
        .change_tenant_issue_definition(&admin, "problem", 1, Some(definition("Incident")))
        .await?;
    assert_eq!(change.revision, 2);
    assert_eq!(store.tenant_definitions().await?.entries["problem"].name, "Incident");
    Ok(())
}

#[tokio::test]
async fn deployed_tenant_catalog_cache_seeds_a_bounded_read() -> Result<()> {
    let broker = Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    store
        .snapshots
        .put(
            LEGACY_CATALOG_KEY,
            include_bytes!("../issues/projection/fixtures/tenant.issue_definitions.v1.json")
                .as_slice()
                .into(),
        )
        .await?;
    assert!(store.tenant_definitions_at(0).await?.entries.is_empty());
    let catalog = store.tenant_definitions_at(1).await?;
    assert_eq!(catalog.entries["kind"].name, "Kind");
    assert_eq!(catalog.entries["kind"].revision, 1);
    Ok(())
}
