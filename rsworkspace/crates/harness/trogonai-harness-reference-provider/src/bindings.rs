wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:trogonai-provider/stream-provider",
    generate_all,
});
use exports::trogonstack::trogonai_provider::provider::Guest;
use trogonstack::trogonai_invocation::invocation_context::Invocation;
use trogonstack::trogonai_provider::{provider_admission::Admission, types::*};
use wit_bindgen::rt::async_support::{StreamReader, spawn_local};

struct Component;
impl Guest for Component {
    async fn models() -> Result<Vec<String>, ProviderError> {
        Ok(vec!["reference/offline".to_owned()])
    }

    async fn stream_turn(
        context: Invocation,
        request: TurnRequest,
        gate: Admission,
    ) -> Result<StreamReader<Result<StreamEvent, ProviderError>>, ProviderError> {
        if context.cancelled() {
            return Err(ProviderError::Cancelled);
        }
        if request.model != "reference/offline" {
            return Err(ProviderError::BadRequest("unsupported model".to_owned()));
        }
        let batch = request
            .messages
            .iter()
            .any(|message| matches!(message, Message::User(user) if user.content == "batch"));
        let cancel_after_content = request
            .messages
            .iter()
            .any(|message| matches!(message, Message::User(user) if user.content == "cancel-after-content"));
        let item_error = request
            .messages
            .iter()
            .any(|message| matches!(message, Message::User(user) if user.content == "item-error"));
        let wait_after_content = request
            .messages
            .iter()
            .any(|message| matches!(message, Message::User(user) if user.content == "content-then-wait"));
        #[cfg(target_arch = "wasm32")]
        let end_after_content = request
            .messages
            .iter()
            .any(|message| matches!(message, Message::User(user) if user.content == "content-then-end"));
        let bypass = request
            .messages
            .iter()
            .any(|m| matches!(m, Message::User(u) if u.content == "bypass"));
        if !bypass {
            gate.admit()
                .await
                .map_err(|_| ProviderError::Unauthorized("host admission refused".to_owned()))?;
        }
        if request
            .messages
            .iter()
            .any(|message| matches!(message, Message::User(user) if user.content == "cancel-before-stream"))
        {
            context.request_cancel();
            return core::future::pending().await;
        }
        if request
            .messages
            .iter()
            .any(|message| matches!(message, Message::User(user) if user.content == "drop-before-stream"))
        {
            drop(context);
            return core::future::pending().await;
        }
        let (mut writer, reader) = wit_stream::new();
        spawn_local(async move {
            let text = if batch {
                (0..32).map(|index| format!("frame-{index}")).collect::<String>()
            } else {
                "offline reference".to_owned()
            };
            if batch {
                let frames = (0..32)
                    .map(|index| Ok(StreamEvent::Content(format!("frame-{index}"))))
                    .collect();
                if !writer.write_all(frames).await.is_empty() {
                    return;
                }
            } else if writer.write_one(Ok(StreamEvent::Content(text.clone()))).await.is_some() {
                return;
            }
            if cancel_after_content {
                context.request_cancel();
                core::future::pending::<()>().await;
            }
            if item_error {
                let _ = writer
                    .write_one(Err(ProviderError::Unauthorized(
                        "synthetic authorization failure".to_owned(),
                    )))
                    .await;
                return;
            }
            if wait_after_content {
                core::future::pending::<()>().await;
            }
            #[cfg(target_arch = "wasm32")]
            if end_after_content {
                drop(writer);
                return core::future::pending().await;
            }
            let outcome = TurnOutcome {
                content: Some(text),
                tool_calls: vec![],
                generation_id: None,
                served_provider: None,
                served_service_tier: None,
                usage: ProviderUsage {
                    input_tokens: Some(0),
                    output_tokens: Some(0),
                    cache_read_tokens: None,
                    cache_write_tokens: None,
                    reasoning_tokens: None,
                },
                billing: None,
                generation_metadata_invalid: false,
                delivery_ambiguous: false,
                provider_result_fault: None,
                provider_failure_cause: None,
                provider_failure_detail: None,
                provider_state_json: None,
                finish_reason: Some(FinishReason::Stop),
            };
            let _ = writer.write_one(Ok(StreamEvent::Finished(outcome))).await;
            drop(gate);
            drop(context);
        });
        Ok(reader)
    }
}
export!(Component);
