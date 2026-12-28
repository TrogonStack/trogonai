use std::io;
use std::time::Duration;

use futures_util::{SinkExt, stream};
use tokio_tungstenite::tungstenite;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use trogon_nats::jetstream::{
    ClaimBucket, ClaimBucketBinding, ClaimCheckPublisher, MaxPayload, MockJetStreamPublisher, MockObjectStore,
    StreamMaxAge,
};
use trogon_nats::{DottedNatsToken, NatsToken};
use trogon_std::NonZeroDuration;

use super::*;
use crate::source::discord::config::{DiscordBotToken, DiscordConfig};

fn config() -> DiscordConfig {
    DiscordConfig {
        bot_token: Some(DiscordBotToken::new("fixture-token").unwrap()),
        intents: twilight_model::gateway::Intents::GUILDS,
        subject_prefix: DottedNatsToken::new("discord").unwrap(),
        stream_name: NatsToken::new("DISCORD").unwrap(),
        stream_max_age: StreamMaxAge::from_secs(3600).unwrap(),
        nats_ack_timeout: NonZeroDuration::from_secs(5).unwrap(),
    }
}

fn publisher(mock: MockJetStreamPublisher) -> ClaimCheckPublisher<MockJetStreamPublisher, MockObjectStore> {
    ClaimCheckPublisher::new(
        mock,
        ClaimBucketBinding::for_test(MockObjectStore::new(), ClaimBucket::default()),
        MaxPayload::from_server_limit(usize::MAX),
    )
}

#[tokio::test]
async fn receive_errors_do_not_discard_later_events_before_end_of_stream() {
    let mock = MockJetStreamPublisher::new();
    let incoming = stream::iter([
        Err(io::Error::from(io::ErrorKind::ConnectionReset)),
        Ok(Message::Text(
            r#"{"op":0,"t":"MESSAGE_CREATE","d":{"id":"7","guild_id":"42"}}"#.to_owned(),
        )),
    ]);
    run(publisher(mock.clone()), config(), incoming).await;
    assert_eq!(mock.published_subjects(), ["discord.message_create"]);
    let messages = mock.published_messages();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&messages[0].payload).unwrap(),
        serde_json::json!({"id": "7", "guild_id": "42"})
    );
}

async fn accept_shard(listener: &tokio::net::TcpListener) -> tokio_tungstenite::WebSocketStream<tokio::net::TcpStream> {
    let (socket, _) = listener.accept().await.unwrap();
    let mut websocket = tokio_tungstenite::accept_async(socket).await.unwrap();
    websocket
        .send(tungstenite::Message::text(
            r#"{"op":10,"d":{"heartbeat_interval":45000},"s":null,"t":null}"#,
        ))
        .await
        .unwrap();
    websocket
}

fn message_create(sequence: u64, id: &str) -> tungstenite::Message {
    tungstenite::Message::text(format!(
        r#"{{"op":0,"t":"MESSAGE_CREATE","s":{sequence},"d":{{"id":"{id}","guild_id":"42"}}}}"#
    ))
}

#[tokio::test]
async fn events_keep_flowing_after_discord_closes_the_connection() {
    trogon_std::tls::install_default_crypto_provider();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway_url = format!("ws://{}", listener.local_addr().unwrap());
    let discord = tokio::spawn(async move {
        let mut first = accept_shard(&listener).await;
        first.send(message_create(1, "before-close")).await.unwrap();
        first
            .close(Some(CloseFrame {
                code: tungstenite::protocol::frame::coding::CloseCode::Away,
                reason: "".into(),
            }))
            .await
            .unwrap();

        let mut second = accept_shard(&listener).await;
        second.send(message_create(2, "after-close")).await.unwrap();
        while second.next().await.is_some() {}
    });
    let config = config();
    let shard = twilight_gateway::Shard::with_config(
        twilight_gateway::ShardId::ONE,
        twilight_gateway::ConfigBuilder::new("fixture-token".to_owned(), config.intents)
            .proxy_url(gateway_url)
            .build(),
    );
    let mock = MockJetStreamPublisher::new();

    let published_ids = || {
        mock.published_messages()
            .iter()
            .map(|message| {
                serde_json::from_slice::<serde_json::Value>(&message.payload).unwrap()["id"]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect::<Vec<_>>()
    };
    tokio::select! {
        () = run(publisher(mock.clone()), config, shard) => {}
        () = async {
            while published_ids().len() < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        } => {}
        () = tokio::time::sleep(Duration::from_secs(20)) => {}
    }
    discord.abort();

    assert_eq!(published_ids(), ["before-close", "after-close"]);
}
