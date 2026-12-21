use crate::{BoardAction, BoardCommand, Family, InvalidRequest, Store, test_support::Server};

#[tokio::test]
async fn new_boards_require_underscores_and_legacy_boards_keep_their_streams() -> anyhow::Result<()> {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let legacy = "brd-01jd0000000000000000000001";
    let current = "brd_01jd0000000000000000000001";
    let create = |id: &str, name: &str| BoardCommand {
        board_id: id.into(),
        action: BoardAction::Create { name: name.into() },
    };
    let previous = create(legacy, "Existing");
    assert!(matches!(store.board(&previous).await, Err(e) if e.is::<InvalidRequest>()));

    // Seed a board as it was written before the separator changed.
    let adapter = store.aggregate(legacy, Family::Board)?;
    let snapshots = store.snapshot(legacy);
    Box::pin(snapshots.command(&adapter, &previous).execute()).await?;
    store.board(&create(current, "New")).await?;
    let path: board_domain::board::ChannelPath = "work".parse()?;
    store
        .board(&BoardCommand {
            board_id: legacy.into(),
            action: BoardAction::CreateChannel { path: path.clone() },
        })
        .await?;
    let old = store.board_state(legacy).await?;
    let new = store.board_state(current).await?;
    assert_eq!(old.name(), Some("Existing"));
    assert_eq!(new.name(), Some("New"));
    assert!(old.channels().contains(&path));
    assert!(!new.channels().contains(&path));
    Ok(())
}
