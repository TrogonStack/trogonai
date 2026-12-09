use anyhow::Result;
use tokio::sync::Barrier;
use trogonai_proto::issues::decode_legacy_owner;

use crate::Store;
use crate::issues::proto::transfer_from_proto;
use crate::test_support::Server;

#[tokio::test]
async fn concurrent_adopters_record_one_terminal_event_for_each_deployed_hop() -> Result<()> {
    let broker = Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    for (owner, departure, arrival) in [
        (
            include_bytes!("fixtures/outbound-owner.json").as_slice(),
            include_bytes!("fixtures/outbound-departure.json").as_slice(),
            include_bytes!("fixtures/outbound-arrival.json").as_slice(),
        ),
        (
            include_bytes!("fixtures/return-owner.json").as_slice(),
            include_bytes!("fixtures/return-departure.json").as_slice(),
            include_bytes!("fixtures/return-arrival.json").as_slice(),
        ),
    ] {
        let transfer = transfer_from_proto(&decode_legacy_owner(owner)?)?;
        if transfer.key == "first" {
            assert_eq!(
                transfer.id().as_str(),
                "760e12e4753684a781e7ce66eaac79431f2dba138e963db601f52a82d2bc433e"
            );
        }
        let board = &transfer.receipt.source.board;
        let destination = &transfer.receipt.destination.board;
        let subject = format!(
            "trogonai.board.v1.events.{board}.issue_transfer.{}",
            transfer.id().as_str()
        );
        let departure_sequence = store.stream().get_info().await?.state.last_sequence + 1;
        for (physical, kind, bytes) in [
            (board, "issue.transferred_out", departure),
            (destination, "issue.transferred_in", arrival),
        ] {
            let head = store.stream().get_info().await?.state.last_sequence;
            assert!(
                store
                    .seed_fixture_event(
                        head,
                        format!("trogonai.board.v1.events.{physical}.issue.issues"),
                        kind,
                        &transfer.actor,
                        bytes.to_vec()
                    )
                    .await?
            );
        }
        let start = Barrier::new(2);
        let attempt = || async {
            start.wait().await;
            store.adopt_historical_transfer(&transfer, departure_sequence).await
        };
        let (first, second) = tokio::join!(attempt(), attempt());
        assert!(first?);
        assert!(second?);
        let record = store.stream().get_first_raw_message_by_subject(&subject, 1).await?;
        assert_eq!(
            store.stream().get_last_raw_message_by_subject(&subject).await?.sequence,
            record.sequence
        );
        assert!(store.adopt_historical_transfer(&transfer, departure_sequence).await?);
        assert_eq!(
            store.stream().get_last_raw_message_by_subject(&subject).await?.sequence,
            record.sequence
        );
    }
    Ok(())
}

#[tokio::test]
async fn adopted_receipt_replays_without_consulting_the_ledger() -> Result<()> {
    let broker = Server::start().await;
    let store = Store::open(broker.jetstream().await).await?;
    let transfer = transfer_from_proto(&decode_legacy_owner(include_bytes!("fixtures/outbound-owner.json"))?)?;
    let source = format!(
        "trogonai.board.v1.events.{}.issue.issues",
        transfer.receipt.source.board
    );
    let destination = format!(
        "trogonai.board.v1.events.{}.issue.issues",
        transfer.receipt.destination.board
    );
    let departure_sequence = store.stream().get_info().await?.state.last_sequence + 1;
    for (subject, kind, bytes) in [
        (
            &source,
            "issue.transferred_out",
            include_bytes!("fixtures/outbound-departure.json").as_slice(),
        ),
        (
            &destination,
            "issue.transferred_in",
            include_bytes!("fixtures/outbound-arrival.json").as_slice(),
        ),
    ] {
        let head = store.stream().get_info().await?.state.last_sequence;
        assert!(
            store
                .seed_fixture_event(head, subject.clone(), kind, &transfer.actor, bytes.to_vec())
                .await?
        );
    }
    assert!(store.adopt_historical_transfer(&transfer, departure_sequence).await?);
    store.stream().purge().filter(destination).await?;
    let replay = store.adopt_historical_transfer(&transfer, departure_sequence).await?;
    assert!(replay, "an adopted receipt depends only on its terminal process record");
    Ok(())
}
