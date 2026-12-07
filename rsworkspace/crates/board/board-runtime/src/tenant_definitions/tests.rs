use super::*;
use crate::access::Caller;
use crate::test_support::Server;
use board_domain::board::{AccessContext, Principal};
use board_domain::tenant_definitions::DefinitionKind;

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
