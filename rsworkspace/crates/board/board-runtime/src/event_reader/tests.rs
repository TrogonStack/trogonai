use anyhow::Result;
use async_nats::jetstream::stream::{Config, Stream};

use super::{EventReader, next_event};
use crate::test_support::Server;

async fn stream(server: &Server, subjects: &[&str]) -> Result<Stream> {
    let js = server.jetstream().await;
    let stream = js
        .create_stream(Config {
            name: "READER".into(),
            subjects: vec!["reader.>".into()],
            ..Default::default()
        })
        .await?;
    for subject in subjects {
        js.publish((*subject).to_owned(), "".into()).await?.await?;
    }
    Ok(stream)
}

async fn sequences(stream: &Stream, filters: &[&str], from: u64) -> Result<Vec<u64>> {
    let mut reader = EventReader::new(stream, filters.iter().map(|&filter| filter.to_owned()).collect(), from);
    let mut sequences = Vec::new();
    while let Some(message) = reader.next().await? {
        sequences.push(message.sequence);
    }
    Ok(sequences)
}

#[tokio::test]
async fn finds_the_next_event_and_nothing_past_the_end() -> Result<()> {
    let server = Server::start().await;
    let stream = stream(&server, &["reader.a.1", "reader.b.1", "reader.a.2"]).await?;
    let next = async |filter: &str, from| anyhow::Ok(next_event(&stream, filter, from).await?.map(|m| m.sequence));
    assert_eq!(next("reader.a.*", 1).await?, Some(1));
    assert_eq!(next("reader.a.*", 2).await?, Some(3));
    assert_eq!(next("reader.b.*", 3).await?, None);
    assert_eq!(next("reader.a.*", 100).await?, None);
    Ok(())
}

#[tokio::test]
async fn merges_filters_in_stream_order_and_returns_an_event_once() -> Result<()> {
    let server = Server::start().await;
    let stream = stream(
        &server,
        &[
            "reader.a.1",
            "reader.b.1",
            "reader.c.1",
            "reader.b.2",
            "reader.a.1",
            "reader.b.1",
        ],
    )
    .await?;
    assert_eq!(
        sequences(&stream, &["reader.a.*", "reader.b.*"], 1).await?,
        [1, 2, 4, 5, 6]
    );
    assert_eq!(
        sequences(&stream, &["reader.b.*", "reader.b.1", "reader.>"], 2).await?,
        [2, 3, 4, 5, 6]
    );
    assert!(sequences(&stream, &["reader.c.*"], 4).await?.is_empty());
    assert_eq!(stream.get_info().await?.state.consumer_count, 0);
    Ok(())
}
