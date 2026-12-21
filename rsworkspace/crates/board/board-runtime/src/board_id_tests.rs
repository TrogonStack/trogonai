use crate::{BoardCommand, InvalidRequest, Store, test_support::Server};
use board_domain::board::BoardAction;

#[tokio::test]
async fn board_reads_and_writes_reject_a_hyphenated_id() -> anyhow::Result<()> {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let malformed = "brd-01jd0000000000000000000001";
    let command = BoardCommand {
        board_id: malformed.into(),
        action: BoardAction::Create {
            name: "Engineering".into(),
        },
    };
    assert!(matches!(store.board(&command).await, Err(e) if e.is::<InvalidRequest>()));
    assert!(matches!(store.board_state(malformed).await, Err(e) if e.is::<InvalidRequest>()));
    Ok(())
}
