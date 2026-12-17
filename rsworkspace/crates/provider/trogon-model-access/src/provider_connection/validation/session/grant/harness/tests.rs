use super::*;

#[tokio::test]
async fn converse_events_only_emit_text_for_bounded_complete_replies() {
    let reply = |tokens: u32| {
        serde_json::json!({
            "stopReason":"end_turn",
            "output":{"message":{"role":"assistant","content":[{"text":"ok"}]}},
            "usage":{"inputTokens":4,"outputTokens":tokens,"totalTokens":tokens + 4}
        })
        .to_string()
    };
    let valid = reply(4096);
    let (first, last) = valid.split_at(valid.len() - 1);
    let mut stream = converse_events(Box::pin(stream::iter([
        Ok(first.to_owned().into()),
        Ok(last.to_owned().into()),
    ])));
    assert!(matches!(stream.next().await, Some(Ok(StreamEvent::Content(text))) if text == "ok"));
    assert!(
        matches!(stream.next().await, Some(Ok(StreamEvent::Finished(done))) if done.usage.input_tokens == Some(4) && done.usage.output_tokens == Some(4096))
    );
    assert!(stream.next().await.is_none());

    for body in [
        first.to_owned(),
        reply(4097),
        format!("{valid}{}", " ".repeat(MAX_CONVERSE_JSON_BYTES)),
    ] {
        let mut events = converse_events(Box::pin(stream::iter([Ok(body.into())])));
        assert!(matches!(
            events.next().await,
            Some(Err(ProviderError::OutcomeUnknown(_)))
        ));
        assert!(events.next().await.is_none());
    }
}
