use crate::bindings;
use crate::bindings::exports::trogonstack::trogonai_hook::hook::Guest;
use crate::bindings::trogonstack::trogonai_hook::types::*;
#[cfg(feature = "status")]
use crate::status;

std::thread_local! {
    static PARKED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct Component;

impl Guest for Component {
    fn describe() -> Registration {
        Registration {
            name: if cfg!(feature = "status") {
                "reference-status"
            } else if cfg!(feature = "invalid") {
                "invalid handler!"
            } else if cfg!(feature = "second") {
                "reference-second"
            } else {
                "reference-first"
            }
            .to_owned(),
            events: if cfg!(feature = "status") {
                vec![
                    HookEvent::PostTurnEnd,
                    HookEvent::AttentionRequired,
                    HookEvent::TurnStart,
                    HookEvent::SessionStart,
                    HookEvent::SessionEnd,
                ]
            } else if cfg!(feature = "observer-only") {
                vec![HookEvent::PostTurnEnd]
            } else {
                vec![
                    HookEvent::PreToolUse,
                    HookEvent::Stop,
                    HookEvent::PostTurnEnd,
                    HookEvent::AttentionRequired,
                    HookEvent::PrepareRequest,
                ]
            },
        }
    }

    async fn pre_tool_use(input: PreToolUseInput) -> Result<PreToolUseAction, HandlerError> {
        match input.tool.as_str() {
            "park" => {
                PARKED.with(|parked| parked.set(true));
                core::future::pending().await
            }
            "probe" => Ok(PreToolUseAction::Block(
                PARKED
                    .with(|parked| {
                        if parked.get() {
                            "abandoned guest call survived"
                        } else {
                            "park did not enter"
                        }
                    })
                    .to_owned(),
            )),
            "fail" => Err(HandlerError::Failed("reference failure".to_owned())),
            #[expect(
                clippy::panic,
                reason = "the reference hook traps on purpose so tests can observe a guest trap"
            )]
            "trap" => panic!("reference trap"),
            "invalid" => Ok(PreToolUseAction::Rewrite("[]".to_owned())),
            "block" => Ok(PreToolUseAction::Block("reference block".to_owned())),
            "spin" => loop {
                core::hint::spin_loop();
            },
            _ => {
                let mut args: serde_json::Value = serde_json::from_str(&input.arguments_json)
                    .map_err(|_| HandlerError::Failed("invalid arguments".to_owned()))?;
                let stages = args
                    .as_object_mut()
                    .ok_or_else(|| HandlerError::Failed("object required".to_owned()))?
                    .entry("stages")
                    .or_insert_with(|| serde_json::Value::Array(Vec::new()));
                stages
                    .as_array_mut()
                    .ok_or_else(|| HandlerError::Failed("stages must be an array".to_owned()))?
                    .push(serde_json::Value::String(
                        if cfg!(feature = "second") { "second" } else { "first" }.to_owned(),
                    ));
                Ok(PreToolUseAction::Rewrite(args.to_string()))
            }
        }
    }

    async fn stop(input: StopInput) -> Result<StopAction, HandlerError> {
        match input.assistant_text.as_str() {
            "fail" => Err(HandlerError::Failed("reference stop failure".to_owned())),
            "invalid" if !cfg!(feature = "second") => Ok(StopAction::ContinueOnce(String::new())),
            "continue" | "invalid" => Ok(StopAction::ContinueOnce(
                if cfg!(feature = "second") {
                    "second context"
                } else {
                    "first context"
                }
                .to_owned(),
            )),
            _ => Ok(StopAction::Allow),
        }
    }

    async fn post_turn_end(input: PostTurnEndInput) -> Result<(), HandlerError> {
        #[cfg(feature = "status")]
        return status::post_turn_end(input).await;
        #[cfg(not(feature = "status"))]
        {
            if input.outcome == TurnPresentationOutcome::Failed && !cfg!(feature = "second") {
                return Err(HandlerError::Failed("reference observer failure".to_owned()));
            }
            Ok(())
        }
    }

    /// Appends this variant's stage to both pieces, so a chain shows its order, unless the turn
    /// guidance asks it to fail, trap, or answer with a piece over the host's limit.
    async fn prepare_request(input: PrepareRequestInput) -> Result<PrepareRequestAction, HandlerError> {
        let stage = if cfg!(feature = "second") { "second" } else { "first" };
        match input.turn_guidance.as_str() {
            "fail" => Err(HandlerError::Failed("reference prepare failure".to_owned())),
            #[expect(
                clippy::panic,
                reason = "the reference hook traps on purpose so tests can observe a guest trap"
            )]
            "trap" => panic!("reference trap"),
            "oversize" => Ok(PrepareRequestAction::Replace(Instructions {
                system_prompt: Some("x".repeat(1024 * 1024 + 1)),
                turn_guidance: None,
            })),
            _ => Ok(PrepareRequestAction::Replace(Instructions {
                system_prompt: Some(format!("{} +{stage}", input.system_prompt)),
                turn_guidance: Some(format!("{} +{stage} for {}", input.turn_guidance, input.model)),
            })),
        }
    }

    async fn turn_start(input: TurnStartInput) -> Result<(), HandlerError> {
        Self::lifecycle("turn-start", &input.invocation, None).await
    }

    async fn session_start(input: SessionStartInput) -> Result<(), HandlerError> {
        Self::lifecycle("session-start", &input.invocation, Some(input.resumable)).await
    }

    async fn session_end(input: SessionEndInput) -> Result<(), HandlerError> {
        Self::lifecycle("session-end", &input.invocation, None).await
    }

    async fn attention_required(input: AttentionRequiredInput) -> Result<(), HandlerError> {
        #[cfg(feature = "status")]
        return status::attention_required(input.kind).await;
        #[cfg(not(feature = "status"))]
        {
            if input.kind == AttentionKind::Question && !cfg!(feature = "second") {
                return Err(HandlerError::Failed("reference attention failure".to_owned()));
            }
            Ok(())
        }
    }
}

/// The lifecycle observers pure variants never advertise; the status
/// variant reports each so a test can see the event reach the guest.
impl Component {
    #[allow(clippy::unused_async)]
    async fn lifecycle(event: &str, invocation: &Invocation, resumable: Option<bool>) -> Result<(), HandlerError> {
        #[cfg(feature = "status")]
        return status::lifecycle(event, invocation, resumable).await;
        #[cfg(not(feature = "status"))]
        {
            let _ = (event, invocation, resumable);
            Ok(())
        }
    }
}

bindings::export!(Component with_types_in crate::bindings);
