#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "../src/test_support.rs"]
mod common;
use board_domain::board::{AccessContext, BoardAction, Permission, Principal};
use board_runtime::{
    Store,
    access::Caller,
    views::{ViewError, ViewSpec},
};
use std::collections::BTreeSet;

#[tokio::test]
async fn views_persist_and_stale_edits_cannot_overwrite_or_recreate_a_view() {
    let nats = common::Server::start().await;
    let js = nats.jetstream().await;
    let store = Store::open(js.clone()).await.unwrap();
    let board = "brd-01jd0000000000000000000000";
    let owner = Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person("user-ada".to_owned().try_into().unwrap()),
            groups: BTreeSet::new(),
            role_cap: BTreeSet::from([Permission::Read, Permission::Manage]),
            delegated_cap: None,
        },
        profile_details: None,
        credential_until: None,
        can_create_board: true,
        profile: None,
    };
    store
        .mutate_board(board, &owner, BoardAction::Create { name: "Support".into() })
        .await
        .unwrap();
    let view = ViewSpec {
        description: None,
        icon: None,
        presentation: None,
        name: "Waiting review".into(),
        query: "status:in-review".into(),
        layout: "board".into(),
        filter: None,
        inbox: None,
    };
    let one = store
        .change_view(board, &owner, "personal", "review", 0, Some(view.clone()))
        .await
        .unwrap()
        .unwrap();
    let shared = store
        .change_view(board, &owner, "shared", "review", 0, Some(view.clone()))
        .await
        .unwrap()
        .unwrap();
    let reopened = Store::open(js).await.unwrap();
    assert_eq!(reopened.list_views(board, &owner).await.unwrap().len(), 2);
    let mut limited = owner.clone();
    limited.profile = Some("reporting".into());
    limited.access.delegated_cap = Some(BTreeSet::from([Permission::Read]));
    let visible = reopened.list_views(board, &limited).await.unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].scope, "shared");
    assert!(
        reopened
            .set_view_pin(board, &limited, "shared", "review", shared.revision, true)
            .await
            .unwrap()
            .pinned
    );
    assert!(store.list_views(board, &owner).await.unwrap().iter().all(|v| !v.pinned));
    assert!(
        reopened
            .set_view_pin(board, &limited, "personal", "review", one.revision, true)
            .await
            .is_err()
    );
    let edited = store
        .change_view(board, &owner, "shared", "review", shared.revision, Some(view.clone()))
        .await
        .unwrap()
        .unwrap();
    assert!(reopened.list_views(board, &limited).await.unwrap()[0].pinned);
    store
        .change_view(board, &owner, "shared", "review", edited.revision, None)
        .await
        .unwrap();
    let recreated = store
        .change_view(board, &owner, "shared", "review", 0, Some(view.clone()))
        .await
        .unwrap()
        .unwrap();
    assert!(recreated.revision > edited.revision);
    assert!(!reopened.list_views(board, &limited).await.unwrap()[0].pinned);
    assert!(
        reopened
            .set_view_pin(board, &limited, "shared", "review", shared.revision, true)
            .await
            .is_err()
    );
    assert!(
        reopened
            .change_view(board, &limited, "shared", "review", shared.revision, None)
            .await
            .is_err()
    );
    let (a, b) = tokio::join!(
        store.change_view(board, &owner, "personal", "review", one.revision, Some(view.clone())),
        reopened.change_view(board, &owner, "personal", "review", one.revision, Some(view.clone()))
    );
    assert_ne!(a.is_ok(), b.is_ok());
    let current = a.or(b).unwrap().unwrap();
    reopened
        .change_view(board, &owner, "personal", "review", current.revision, None)
        .await
        .unwrap();
    let replacement = reopened
        .change_view(board, &owner, "personal", "review", 0, Some(view.clone()))
        .await
        .unwrap()
        .unwrap();
    assert!(replacement.revision > current.revision);
    let stale = reopened
        .change_view(board, &owner, "personal", "review", current.revision, None)
        .await
        .unwrap_err();
    assert!(matches!(stale.downcast_ref::<ViewError>(), Some(ViewError::Conflict)));
}
