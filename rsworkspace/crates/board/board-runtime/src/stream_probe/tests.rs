use anyhow::Result;
use async_nats::jetstream::stream::{Config, Stream};

use super::{has_next, next_sequence};
use crate::test_support::Server;

async fn stream(server: &Server) -> Result<Stream> {
    let js = server.jetstream().await;
    let stream = js
        .create_stream(Config {
            name: "PROBE".into(),
            subjects: vec!["probe.>".into()],
            ..Default::default()
        })
        .await?;
    for subject in ["probe.a.1", "probe.b.1", "probe.a.2"] {
        js.publish(subject, "".into()).await?.await?;
    }
    Ok(stream)
}

#[tokio::test]
async fn finds_the_next_match_and_nothing_past_the_end() -> Result<()> {
    let server = Server::start().await;
    let stream = stream(&server).await?;
    assert_eq!(next_sequence(&stream, "probe.a.*", 1).await?, Some(1));
    assert_eq!(next_sequence(&stream, "probe.a.*", 2).await?, Some(3));
    assert_eq!(next_sequence(&stream, "probe.b.*", 3).await?, None);
    assert_eq!(next_sequence(&stream, "probe.a.*", 4).await?, None);
    assert_eq!(next_sequence(&stream, "probe.a.*", 100).await?, None);
    Ok(())
}

#[tokio::test]
async fn any_filter_can_match() -> Result<()> {
    let server = Server::start().await;
    let stream = stream(&server).await?;
    let filters = ["probe.b.*".to_owned(), "probe.a.*".to_owned()];
    assert!(has_next(&stream, &filters, 3).await?);
    assert!(!has_next(&stream, &filters[..1], 3).await?);
    assert!(!has_next(&stream, &filters, 4).await?);
    Ok(())
}
