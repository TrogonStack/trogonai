use super::*;
use crate::test_support::Server;
use board_domain::issue_book::{IssueLocation, Transfer, TransferIdentity, TransferReceipt};
use tokio::sync::Barrier;
use trogon_decider_testing::terminal_reason;

const BOARD: &str = "brd_01jd0000000000000000000060";
const ROOT: &str = "iss_01jd000000brd0000000000000";

fn home(board: &str) -> Binding {
    Binding::Home(v1::IssueLocation {
        board: board.into(),
        id: ROOT.into(),
        number: 3,
    })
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
    let (left, right) = tokio::join!(attempt(BOARD), attempt("brd_01jd0000000000000000000061"));
    let (winner, error) = match (left, right) {
        (Ok(()), Err(e)) => (BOARD, e),
        (Err(e), Ok(())) => ("brd_01jd0000000000000000000061", e),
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

#[test]
fn home_binding_rejects_missing_resource_ids() {
    let location = v1::IssueLocation {
        board: BOARD.into(),
        id: String::new(),
        number: 3,
    };
    assert!(matches!(
        Binding::decode(EventData::new("issue.home", &location.encode_to_vec())),
        Err(BindingError::Invalid)
    ));
}

fn owner(revision: u64, destination: &str) -> Binding {
    let identity = TransferIdentity::new(
        IssueLocation {
            board: "brd_01jd0000000000000000000061".into(),
            id: ROOT.into(),
            number: 1,
        },
        destination,
        "actor",
        "key",
        None,
    )
    .unwrap();
    let transfer = Transfer {
        receipt: TransferReceipt {
            transfer_id: identity.id(),
            revision,
            destination: IssueLocation {
                board: destination.into(),
                ..identity.source.clone()
            },
            source: identity.source,
        },
        home: BOARD.into(),
        home_number: 1,
        channel: "dev".parse().unwrap(),
        actor: identity.actor,
        key: identity.key,
        expected: identity.expected,
        destination_step_id: None,
    };
    Binding::Owner(Box::new(crate::issues::proto::transfer_to_proto(&transfer)))
}

#[test]
fn only_home_bindings_are_permanent() {
    let state = Bound::default();
    assert_eq!(terminal_reason(&state), None);
    let home_state = state.evolve(&home(BOARD)).unwrap();
    assert_eq!(
        terminal_reason(&home_state),
        Some(IssueHomeBindingTerminalReason::Bound)
    );
    assert_eq!(home_state.0, Some(home(BOARD)));
    let owner_state = Bound::default().evolve(&owner(1, BOARD)).unwrap();
    assert_eq!(terminal_reason(&owner_state), None);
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
        Binding::decode(EventData::new("issue.owner", &before.payload))?,
        Some(owner(4, BOARD))
    );
    store.bind_issue_record(BOARD, "actor", ROOT, owner(4, BOARD)).await?;
    let conflict = store
        .bind_issue_record(BOARD, "actor", ROOT, owner(4, "brd_01jd0000000000000000000062"))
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
