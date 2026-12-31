use super::*;
use crate::access::Caller;
use crate::test_support::Server;
use board_domain::board::{AccessContext, Principal};
use board_domain::tenant_definitions::DefinitionKind;
use buffa::Message;
use trogon_decider_runtime::{SnapshotPayloadEncode, SnapshotType, StreamPosition, snapshot::EncodedSnapshot};
use trogonai_board_coordination_proto::tenants::state_v1;

const PROBLEM_ID: &str = "def_00000000000000000000000001";

const CUSTOM_PROBLEM_ID: &str = "def_00000000000000000000000002";

const GHOST_ID: &str = "def_00000000000000000000000003";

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
        id: PROBLEM_ID.into(),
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
        .change_tenant_issue_definition(&admin, PROBLEM_ID, 0, Some(definition("Bug")))
        .await?;
    let first_head = store.stream.get_info().await?.state.last_sequence;
    store
        .change_tenant_issue_definition(&admin, PROBLEM_ID, 1, Some(definition("Incident")))
        .await?;

    let at_first = store.tenant_definitions_at(first_head).await?;
    assert_eq!(at_first.entries[PROBLEM_ID].name, "Bug");
    assert_eq!(store.tenant_definitions().await?.entries[PROBLEM_ID].name, "Incident");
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
    state: &state_v1::TenantDefinitionsStateSnapshot,
) -> Result<()> {
    let snapshot_type = state_v1::TenantDefinitionsStateSnapshot::snapshot_type()?;
    let payload = SnapshotPayloadEncode::encode(state)?;
    let bytes =
        EncodedSnapshot::new(snapshot_type.as_str(), StreamPosition::try_new(position)?, payload).into_bytes()?;
    bucket.put(snapshot_key()?, bytes.into()).await?;
    Ok(())
}

#[tokio::test]
async fn tenant_reads_reuse_the_decider_command_snapshot() -> Result<()> {
    let broker = Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let admin = admin();

    store
        .change_tenant_issue_definition(&admin, PROBLEM_ID, 0, Some(definition("Bug")))
        .await?;
    let head = store.stream.get_info().await?.state.last_sequence;
    let mut ghost = Catalog::default();
    ghost.entries.insert(GHOST_ID.into(), identified(GHOST_ID, "Ghost"));
    let snapshot = state_v1::TenantDefinitionsStateSnapshot::from(&ghost);
    let bucket = broker.jetstream().await.get_key_value("board-snapshots").await?;
    put_snapshot(&bucket, head, &snapshot).await?;

    let at_head = store.tenant_definitions_at(head).await?;
    assert_eq!(at_head.entries[GHOST_ID].name, "Ghost");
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
            CUSTOM_PROBLEM_ID,
            0,
            Some(identified(CUSTOM_PROBLEM_ID, "Custom Bug")),
        )
        .await?;
    let created_head = store.stream.get_info().await?.state.last_sequence;
    store
        .change_tenant_issue_definition(
            &admin,
            CUSTOM_PROBLEM_ID,
            1,
            Some(identified(CUSTOM_PROBLEM_ID, "Custom Incident")),
        )
        .await?;
    store
        .change_tenant_issue_definition(&admin, CUSTOM_PROBLEM_ID, 2, None)
        .await?;
    let deleted_head = store.stream.get_info().await?.state.last_sequence;

    let _ = bucket.delete(snapshot_key()?).await;
    let at_created = store.tenant_definitions_at(created_head).await?;
    assert_eq!(at_created.entries[CUSTOM_PROBLEM_ID].name, "Custom Bug");

    bucket.put(snapshot_key()?, b"not a snapshot".to_vec().into()).await?;
    let at_created = store.tenant_definitions_at(created_head).await?;
    assert_eq!(at_created.entries[CUSTOM_PROBLEM_ID].name, "Custom Bug");

    put_snapshot(
        &bucket,
        created_head + 100,
        &state_v1::TenantDefinitionsStateSnapshot::default(),
    )
    .await?;
    let at_created = store.tenant_definitions_at(created_head).await?;
    assert_eq!(at_created.entries[CUSTOM_PROBLEM_ID].name, "Custom Bug");

    let at_deleted = store.tenant_state_at(deleted_head).await?;
    assert!(at_deleted.starter_initialized());
    assert!(
        !at_deleted
            .clone()
            .into_catalog()
            .entries
            .contains_key(CUSTOM_PROBLEM_ID)
    );
    assert_eq!(
        state_v1::TenantDefinitionsStateSnapshot::from(at_deleted)
            .revisions
            .iter()
            .find(|entry| entry.id == CUSTOM_PROBLEM_ID)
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
        .change_tenant_issue_definition(&admin, PROBLEM_ID, 0, Some(definition("Bug")))
        .await?;
    let head = store.stream.get_info().await?.state.last_sequence;
    let bucket = broker.jetstream().await.get_key_value("board-snapshots").await?;
    let malformed = state_v1::TenantDefinitionsStateSnapshot {
        entries: vec![state_v1::DefinitionEntry {
            id: "broken".into(),
            definition: v1::Definition::default().into(),
        }],
        ..Default::default()
    };
    put_snapshot(&bucket, head, &malformed).await?;
    assert_eq!(store.tenant_definitions_at(head).await?.entries[PROBLEM_ID].name, "Bug");
    put_snapshot(&bucket, head, &malformed).await?;
    let change = store
        .change_tenant_issue_definition(&admin, PROBLEM_ID, 1, Some(definition("Incident")))
        .await?;
    assert_eq!(change.revision, 2);
    assert_eq!(store.tenant_definitions().await?.entries[PROBLEM_ID].name, "Incident");
    Ok(())
}

#[tokio::test]
async fn tenant_catalog_ids_reject_unprefixed_history_at_startup() -> Result<()> {
    let broker = Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let mut bug = identified("bug", "Bug");
    bug.revision = 1;
    let changed = v1::DefinitionChanged {
        id: bug.id.clone(),
        revision: bug.revision,
        definition: v1::Definition::from(&bug).into(),
    };
    assert!(
        store
            .seed_fixture_event(
                0,
                SUBJECT.into(),
                "trogonai.board.tenants.v1.DefinitionChanged",
                "board-service",
                changed.encode_to_vec()
            )
            .await?
    );
    assert!(
        store
            .seed_fixture_event(
                1,
                SUBJECT.into(),
                "trogonai.board.tenants.v1.StarterInitialized",
                "board-service",
                Vec::new()
            )
            .await?
    );
    let reopened = Store::open(broker.jetstream().await).await?;
    let error = reopened.provision_starter_definitions().await.unwrap_err();
    assert!(format!("{error:#}").contains("tenant definition ID"), "{error:#}");
    assert_eq!(reopened.stream.get_info().await?.state.last_sequence, 2);
    Ok(())
}
