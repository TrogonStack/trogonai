use super::{Gateway, Store, TestAuthority, api, common};
use board_domain::board::{BoardAction, ChannelPattern, Grant, Grantee, Permission};
use board_server::auth::Authority;
use connectrpc::{ErrorCode, Protocol};
use serde_json::Value;
use std::sync::Arc;
use ulid::Ulid;

fn board_id() -> String {
    format!("brd_{}", Ulid::generate().to_string().to_lowercase())
}

fn listed(response: &api::ListBoardsResponse) -> Vec<(String, String)> {
    response
        .boards
        .iter()
        .map(|board| (board.id.clone(), board.name.clone()))
        .collect()
}

#[tokio::test]
async fn list_boards_returns_only_boards_the_caller_can_read_over_rpc_and_rest() -> anyhow::Result<()> {
    let broker = common::Server::start().await;
    let auth = Arc::new(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    });
    let store = Store::open(broker.jetstream().await).await?;
    let gateway = Gateway {
        store: store.clone(),
        auth: auth.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("http://{}", listener.local_addr()?);
    let server = tokio::spawn(async move { axum::serve(listener, gateway.router()).await });
    let owner = board_client::connect(&endpoint, Protocol::Connect, Some(&auth.owner), None)?;
    let observer = board_client::connect(&endpoint, Protocol::Grpc, Some(&auth.observer), None)?;
    let anonymous = board_client::connect(&endpoint, Protocol::Connect, None, None)?;

    assert_eq!(
        anonymous
            .list_boards(api::ListBoardsRequest::default())
            .await
            .unwrap_err()
            .code,
        ErrorCode::Unauthenticated
    );
    assert!(
        owner
            .list_boards(api::ListBoardsRequest::default())
            .await?
            .into_owned()
            .boards
            .is_empty(),
        "a tenant with no boards lists none"
    );

    // Created in reverse name order so the list proves it sorts by name.
    let zebra = board_id();
    let alpha = board_id();
    let private = board_id();
    for (id, name) in [(&zebra, "Zebra"), (&alpha, "Alpha"), (&private, "Private")] {
        owner
            .mutate_board(api::MutateBoardRequest {
                board_id: id.clone(),
                action: Some(api::mutate_board_request::Action::CreateName(name.into())),
                ..Default::default()
            })
            .await?;
    }
    assert_eq!(
        listed(&owner.list_boards(api::ListBoardsRequest::default()).await?.into_owned()),
        [
            (alpha.clone(), "Alpha".into()),
            (private.clone(), "Private".into()),
            (zebra.clone(), "Zebra".into())
        ]
    );
    assert!(
        observer
            .list_boards(api::ListBoardsRequest::default())
            .await?
            .into_owned()
            .boards
            .is_empty(),
        "no grant on any board lists none"
    );

    let owner_caller = auth.caller(&store, &alpha, &auth.owner, None).await?;
    let observer_caller = auth.caller(&store, &alpha, &auth.observer, None).await?;
    // Alpha: read everywhere. Private: read on one channel only.
    store
        .mutate_board(
            &alpha,
            &owner_caller,
            BoardAction::Grant(Grant {
                id: "observer".into(),
                grantee: Grantee::Individual(observer_caller.access.principal.clone()),
                permissions: [Permission::Read].into(),
                pattern: ChannelPattern::Everywhere,
            }),
        )
        .await?;
    owner
        .write_message(api::WriteMessageRequest {
            board_id: private.clone(),
            action: Some(
                api::Post {
                    channel: "dev/open".into(),
                    content: buffa::MessageField::some(api::Content {
                        markdown: "hello".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                }
                .into(),
            ),
            ..Default::default()
        })
        .await?;
    assert_eq!(
        listed(
            &observer
                .list_boards(api::ListBoardsRequest::default())
                .await?
                .into_owned()
        ),
        [(alpha.clone(), "Alpha".into())]
    );
    store
        .mutate_board(
            &private,
            &owner_caller,
            BoardAction::Grant(Grant {
                id: "observer".into(),
                grantee: Grantee::Individual(observer_caller.access.principal.clone()),
                permissions: [Permission::Read].into(),
                pattern: ChannelPattern::Exact("dev/open".parse()?),
            }),
        )
        .await?;
    assert_eq!(
        listed(
            &observer
                .list_boards(api::ListBoardsRequest::default())
                .await?
                .into_owned()
        ),
        [(alpha.clone(), "Alpha".into()), (private.clone(), "Private".into())],
        "reading one channel is enough to see the board"
    );

    let http = reqwest::Client::new();
    for retired in [
        http.get(format!("{endpoint}/v1/boards")),
        http.post(format!("{endpoint}/trogonai.board.v1.BoardService/ListBoards"))
            .json(&serde_json::json!({})),
    ] {
        let response = retired.bearer_auth(&auth.observer).send().await?;
        assert_eq!(response.status(), reqwest::StatusCode::NOT_FOUND);
    }

    let rest: Value = http
        .get(format!("{endpoint}/v1alpha1/boards"))
        .bearer_auth(&auth.observer)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(
        rest["boards"],
        serde_json::json!([{"id": alpha, "name": "Alpha"}, {"id": private, "name": "Private"}])
    );
    server.abort();
    Ok(())
}
