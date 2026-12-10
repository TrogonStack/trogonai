use super::*;
use crate::test_support::Server;
use tokio::sync::Barrier;

const BOARD: &str = "brd-01jd0000000000000000000060";
const ROOT: &str = "thr-01jd000000brd0000000000000";

fn home(board: &str) -> Binding {
    Binding::Home(v1::IssueLocation {
        board: board.into(),
        id: ROOT.into(),
        number: 3,
    })
}

#[test]
fn deployed_home_json_binds_only_the_board() {
    let bytes = include_bytes!("fixtures/legacy-home.json");
    let decoded = Binding::decode(EventData::new("issue.home", bytes))
        .unwrap()
        .into_decoded()
        .unwrap();
    let state = Bound::default().evolve(&decoded).unwrap();
    assert!(matches!(
        state.compare(&home("brd-01jd0000000000000000000050")),
        Err(BindingError::AlreadyBound)
    ));
    assert!(matches!(state.compare(&home("elsewhere")), Err(BindingError::Conflict)));
}

#[tokio::test]
async fn divergent_home_bindings_race_on_the_issue_home_subject() -> Result<()> {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let barrier = Barrier::new(2);
    let attempt = |board: &'static str| {
        let store = &store;
        let barrier = &barrier;
        async move {
            barrier.wait().await;
            store.bind_issue_record(BOARD, "actor", ROOT, home(board)).await
        }
    };
    let (left, right) = tokio::join!(attempt(BOARD), attempt("brd-01jd0000000000000000000061"));
    let (winner, error) = match (left, right) {
        (Ok(()), Err(e)) => (BOARD, e),
        (Err(e), Ok(())) => ("brd-01jd0000000000000000000061", e),
        _ => anyhow::bail!("expected one conflicting home binding"),
    };
    assert!(matches!(
        error.downcast_ref::<BindingError>(),
        Some(BindingError::Conflict)
    ));
    let subject = format!("trogonai.board.v1.events.{BOARD}.issue_home.{ROOT}");
    let at = store.stream().get_last_raw_message_by_subject(&subject).await?.sequence;
    store.bind_issue_record(BOARD, "actor", ROOT, home(winner)).await?;
    assert_eq!(
        store.stream().get_last_raw_message_by_subject(&subject).await?.sequence,
        at
    );
    Ok(())
}

fn owner(revision: u64, destination: &str) -> Binding {
    let location = v1::IssueLocation {
        board: BOARD.into(),
        id: ROOT.into(),
        number: 1,
    };
    let transfer = v1::Transfer {
        receipt: v1::TransferReceipt {
            revision,
            source: location.clone().into(),
            destination: v1::IssueLocation {
                board: destination.into(),
                ..location
            }
            .into(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    };
    Binding::Owner(Box::new(transfer))
}

#[tokio::test]
async fn owner_revision_is_monotonic_across_concurrent_writes_and_retries() -> Result<()> {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await?;
    let barrier = Barrier::new(2);
    let write = |revision| {
        let store = &store;
        let barrier = &barrier;
        async move {
            barrier.wait().await;
            store
                .bind_issue_record(BOARD, "actor", ROOT, owner(revision, BOARD))
                .await
        }
    };
    let (older, newer) = tokio::join!(write(2), write(4));
    older?;
    newer?;
    let subject = format!("trogonai.board.v1.events.{BOARD}.issue_owner.{ROOT}");
    let before = store.stream().get_last_raw_message_by_subject(&subject).await?;
    assert_eq!(
        Binding::decode(EventData::new("issue.owner", &before.payload))?.into_decoded(),
        Some(owner(4, BOARD))
    );
    store.bind_issue_record(BOARD, "actor", ROOT, owner(4, BOARD)).await?;
    let conflict = store
        .bind_issue_record(BOARD, "actor", ROOT, owner(4, "elsewhere"))
        .await
        .unwrap_err();
    assert!(matches!(
        conflict.downcast_ref::<BindingError>(),
        Some(BindingError::Conflict)
    ));
    assert_eq!(
        store.stream().get_last_raw_message_by_subject(&subject).await?.sequence,
        before.sequence
    );
    Ok(())
}

#[test]
fn deployed_json_owner_orders_new_commands_by_receipt_revision() {
    let prior = Binding::decode(EventData::new(
        "issue.owner",
        include_bytes!("fixtures/legacy-owner.json"),
    ))
    .unwrap()
    .into_decoded()
    .unwrap();
    let Binding::Owner(transfer) = &prior else {
        panic!("expected owner");
    };
    let state = Bound::default().evolve(&prior).unwrap();
    assert!(matches!(state.compare(&prior), Err(BindingError::AlreadyBound)));
    let mut newer = transfer.clone();
    newer.receipt = v1::TransferReceipt {
        revision: transfer.receipt.revision + 1,
        ..(*transfer.receipt).clone()
    }
    .into();
    assert!(state.compare(&Binding::Owner(newer)).is_ok());
}
