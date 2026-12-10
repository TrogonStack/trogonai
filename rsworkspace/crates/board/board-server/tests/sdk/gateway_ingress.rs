use super::{Gateway, Store, TestAuthority, api, common};
use anyhow::Result;
use board_domain::gateway_ingress::{GatewayIntegration, GatewayPoisonDelivery};
use connectrpc::{ErrorCode, Protocol};
use std::sync::Arc;
use std::time::Duration;
use ulid::Ulid;

fn integration() -> api::GatewayIntegration {
    api::GatewayIntegration {
        source: "slack".into(),
        integration_id: "support".into(),
        ..Default::default()
    }
}

fn slack_channel(channel_id: &str) -> api::GatewayLocation {
    api::GatewayLocation {
        location: Some(api::gateway_location::Location::SlackChannel(Box::new(
            api::GatewaySlackChannel {
                team_id: "T01".into(),
                channel_id: channel_id.into(),
                ..Default::default()
            },
        ))),
        ..Default::default()
    }
}

fn github_repository(repository_id: u64) -> api::GatewayLocation {
    api::GatewayLocation {
        location: Some(api::gateway_location::Location::GithubRepository(Box::new(
            api::GatewayGitHubRepository {
                repository_id,
                ..Default::default()
            },
        ))),
        ..Default::default()
    }
}

fn bind(
    board: &str,
    integration: api::GatewayIntegration,
    location: api::GatewayLocation,
) -> api::BindGatewayLocationRequest {
    api::BindGatewayLocationRequest {
        board_id: board.into(),
        integration: buffa::MessageField::some(integration),
        location: buffa::MessageField::some(location),
        ..Default::default()
    }
}

fn unbind(board: &str, location: api::GatewayLocation) -> api::UnbindGatewayLocationRequest {
    api::UnbindGatewayLocationRequest {
        board_id: board.into(),
        integration: buffa::MessageField::some(integration()),
        location: buffa::MessageField::some(location),
        ..Default::default()
    }
}

fn list(board: &str) -> api::ListGatewayBindingsRequest {
    api::ListGatewayBindingsRequest {
        board_id: board.into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn board_managers_bind_list_and_unbind_gateway_locations() -> Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::new().to_string(),
        observer: Ulid::new().to_string(),
    });
    let gateway = Gateway {
        store: Store::open(broker.jetstream().await).await?,
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, gateway.router()).await });
    let owner = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    let observer = board_client::connect(&endpoint, Protocol::Grpc, Some(&auth.observer), None)?;
    let anonymous = board_client::connect(&endpoint, Protocol::Connect, None, None)?;
    let board = format!("brd-{}", Ulid::new().to_string().to_lowercase());
    owner
        .mutate_board(serde_json::from_value(
            serde_json::json!({"boardId":board,"createName":"Support"}),
        )?)
        .await?;

    let bound = owner
        .bind_gateway_location(bind(&board, integration(), slack_channel("C01")))
        .await?
        .into_owned();
    assert_eq!(bound.board_id, board);
    assert_eq!(bound.location.into_option(), Some(slack_channel("C01")));
    let github = api::GatewayIntegration {
        source: "github".into(),
        integration_id: "app".into(),
        ..Default::default()
    };
    owner
        .bind_gateway_location(bind(&board, github.clone(), github_repository(42)))
        .await?;

    let listed = owner.list_gateway_bindings(list(&board)).await?.into_owned();
    let entries = listed
        .entries
        .iter()
        .map(|entry| {
            (
                entry.integration.clone().into_option().unwrap().source,
                entry.location.clone().into_option().unwrap(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        entries,
        [
            ("github".to_owned(), github_repository(42)),
            ("slack".to_owned(), slack_channel("C01"))
        ]
    );

    let taken = owner
        .bind_gateway_location(bind(&board, integration(), slack_channel("C01")))
        .await?
        .into_owned();
    assert_eq!(taken.board_id, board);
    let missing = owner
        .bind_gateway_location(api::BindGatewayLocationRequest {
            board_id: board.clone(),
            integration: buffa::MessageField::some(integration()),
            ..Default::default()
        })
        .await
        .unwrap_err();
    assert_eq!(missing.code, ErrorCode::InvalidArgument);

    for client in [&observer, &anonymous] {
        let denied = client
            .bind_gateway_location(bind(&board, integration(), slack_channel("C02")))
            .await
            .unwrap_err();
        assert!(
            matches!(denied.code, ErrorCode::PermissionDenied | ErrorCode::Unauthenticated),
            "{denied:?}"
        );
        let denied = client.list_gateway_bindings(list(&board)).await.unwrap_err();
        assert!(
            matches!(denied.code, ErrorCode::PermissionDenied | ErrorCode::Unauthenticated),
            "{denied:?}"
        );
        let denied = client
            .unbind_gateway_location(unbind(&board, slack_channel("C01")))
            .await
            .unwrap_err();
        assert!(
            matches!(denied.code, ErrorCode::PermissionDenied | ErrorCode::Unauthenticated),
            "{denied:?}"
        );
    }
    assert_eq!(
        observer.list_gateway_bindings(list(&board)).await.unwrap_err().code,
        ErrorCode::PermissionDenied
    );

    let unbound = owner
        .unbind_gateway_location(unbind(&board, slack_channel("C01")))
        .await?
        .into_owned();
    assert!(unbound.was_bound);
    let again = owner
        .unbind_gateway_location(unbind(&board, slack_channel("C01")))
        .await?
        .into_owned();
    assert!(!again.was_bound);
    let listed = owner.list_gateway_bindings(list(&board)).await?.into_owned();
    assert_eq!(listed.entries.len(), 1);
    owner
        .bind_gateway_location(bind(&board, integration(), slack_channel("C01")))
        .await?;
    assert_eq!(
        owner
            .list_gateway_bindings(list(&board))
            .await?
            .into_owned()
            .entries
            .len(),
        2
    );
    server.abort();
    Ok(())
}

#[tokio::test]
async fn operators_list_dismiss_and_replay_gateway_poison_records() -> Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::new().to_string(),
        observer: Ulid::new().to_string(),
    });
    let store = Store::open(broker.jetstream().await).await?;
    let domain_integration = GatewayIntegration::new("slack", "support")?;
    for delivery_id in ["Ev01", "Ev02"] {
        store
            .keep_gateway_poison_for_test(
                &domain_integration,
                GatewayPoisonDelivery {
                    delivery_id: delivery_id.into(),
                    subject: "slack-support.event.message".into(),
                    stream_sequence: 0,
                    headers: Vec::new(),
                    payload: b"hello".to_vec(),
                },
                "command 0: thread root is missing",
                Duration::from_secs(24 * 60 * 60),
            )
            .await?;
    }
    let gateway = Gateway {
        store,
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, gateway.router()).await });
    let owner = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    let anonymous = board_client::connect(&endpoint, Protocol::Connect, None, None)?;
    let list = || api::ListGatewayPoisonRecordsRequest {
        source: "slack".into(),
        integration_id: "support".into(),
        ..Default::default()
    };

    assert_eq!(
        anonymous.list_gateway_poison_records(list()).await.unwrap_err().code,
        ErrorCode::Unauthenticated
    );
    let records = owner.list_gateway_poison_records(list()).await?.into_owned();
    let ids = records
        .entries
        .iter()
        .map(|record| record.delivery_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["Ev01", "Ev02"]);
    let first = &records.entries[0];
    assert_eq!(first.reason, "command 0: thread root is missing");
    assert!(first.replayable);
    assert!(first.recorded_at_ms > 0);

    let dismiss = |delivery_id: &str, recorded_at_ms: Option<u64>| api::DismissGatewayPoisonRecordRequest {
        source: "slack".into(),
        integration_id: "support".into(),
        delivery_id: delivery_id.into(),
        recorded_at_ms,
        ..Default::default()
    };
    assert_eq!(
        anonymous
            .dismiss_gateway_poison_record(dismiss("Ev01", None))
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unauthenticated
    );
    let stale = owner
        .dismiss_gateway_poison_record(dismiss("Ev01", Some(first.recorded_at_ms - 1)))
        .await
        .unwrap_err();
    assert_eq!(stale.code, ErrorCode::NotFound);
    let dismissed = owner
        .dismiss_gateway_poison_record(dismiss("Ev01", Some(first.recorded_at_ms)))
        .await?
        .into_owned();
    assert_eq!(dismissed.delivery_id, "Ev01");
    assert_eq!(
        owner
            .dismiss_gateway_poison_record(dismiss("Ev01", None))
            .await
            .unwrap_err()
            .code,
        ErrorCode::FailedPrecondition
    );
    assert_eq!(
        owner
            .dismiss_gateway_poison_record(dismiss("Ev09", None))
            .await
            .unwrap_err()
            .code,
        ErrorCode::NotFound
    );

    let replay = api::ReplayGatewayPoisonRecordRequest {
        source: "slack".into(),
        integration_id: "support".into(),
        delivery_id: "Ev02".into(),
        ..Default::default()
    };
    assert_eq!(
        anonymous
            .replay_gateway_poison_record(replay.clone())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unauthenticated
    );
    // No ingress consumes the integration in this server, so the replay has
    // nothing to run the delivery through.
    let unconsumed = owner.replay_gateway_poison_record(replay).await.unwrap_err();
    assert_eq!(unconsumed.code, ErrorCode::FailedPrecondition, "{unconsumed:?}");
    let records = owner.list_gateway_poison_records(list()).await?.into_owned();
    assert_eq!(records.entries.len(), 1);
    assert_eq!(records.entries[0].delivery_id, "Ev02");
    assert_eq!(records.entries[0].replay_attempts, 0);
    server.abort();
    Ok(())
}
