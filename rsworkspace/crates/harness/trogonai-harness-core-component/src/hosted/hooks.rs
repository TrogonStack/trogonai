//! Forward only the lifecycle events the launcher registered for this connection.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::hook as native;
use trogonai_harness_host::Tracer;
use trogonai_harness_tooling::hooks::{HookRuntime, HookRuntimeView};
use trogonai_harness_types::{Disposition, TurnPresentationOutcome};

use crate::bindings::trogonstack::{trogonai::hosted_hooks, trogonai_hook::types as wit};

pub(super) fn runtime() -> Option<HookRuntimeView> {
    let mut hooks = HookRuntime::new(Arc::new(Tracer::disabled()));
    let bridge = Arc::new(Bridge(native::HandlerName::new("hosted.component").ok()?));
    for event in hosted_hooks::events() {
        match event {
            wit::HookEvent::TurnStart => hooks.register_turn_start(bridge.clone()),
            wit::HookEvent::PrepareRequest => hooks.register_prepare_request(bridge.clone()),
            wit::HookEvent::PreToolUse => hooks.register_pre_tool_use(bridge.clone()),
            wit::HookEvent::Stop => hooks.register_stop(bridge.clone()),
            wit::HookEvent::PostTurnEnd => hooks.register_post_turn_end(bridge.clone()),
            _ => return None,
        }
        .ok()?;
    }
    Some(hooks.freeze())
}

struct Bridge(native::HandlerName);

impl native::Hook for Bridge {
    fn name(&self) -> &native::HandlerName {
        &self.0
    }
}

fn invocation(input: native::Invocation) -> Result<wit::Invocation, native::HandlerError> {
    if input.scope.kind() != native::ScopeKind::Acp {
        return Err(native::HandlerError::Failed {
            message: "expected a hosted ACP invocation".to_owned(),
        });
    }
    Ok(wit::Invocation {
        scope: wit::Scope {
            kind: wit::ScopeKind::Acp,
            workspace_root: input.scope.workspace_root().to_string_lossy().into_owned(),
            session: input.scope.session().map(ToString::to_string),
        },
        turn: input.turn.map(|turn| turn.get()),
    })
}

fn error(error: wit::HandlerError) -> native::HandlerError {
    match error {
        wit::HandlerError::Failed(message) => native::HandlerError::Failed { message },
        wit::HandlerError::Cancelled => native::HandlerError::Cancelled,
    }
}

#[async_trait]
impl native::TurnStartHandler for Bridge {
    async fn run(&self, input: native::TurnStartInput) -> Result<(), native::HandlerError> {
        hosted_hooks::turn_start(wit::TurnStartInput {
            invocation: invocation(input.invocation)?,
        })
        .await
        .map_err(error)
    }
}

#[async_trait]
impl native::PrepareRequestHandler for Bridge {
    async fn run(
        &self,
        input: native::PrepareRequestInput,
    ) -> Result<native::PrepareRequestAction, native::HandlerError> {
        let action = hosted_hooks::prepare_request(wit::PrepareRequestInput {
            invocation: invocation(input.invocation)?,
            model: input.model,
            system_prompt: input.system_prompt,
            turn_guidance: input.turn_guidance,
        })
        .await
        .map_err(error)?;
        Ok(match action {
            wit::PrepareRequestAction::Unchanged => native::PrepareRequestAction::Unchanged,
            wit::PrepareRequestAction::Replace(instructions) => native::PrepareRequestAction::Replace {
                system_prompt: instructions.system_prompt,
                turn_guidance: instructions.turn_guidance,
            },
        })
    }
}

#[async_trait]
impl native::PreToolUseHandler for Bridge {
    async fn run(&self, input: native::PreToolUseInput) -> Result<native::PreToolUseAction, native::HandlerError> {
        let action = hosted_hooks::pre_tool_use(wit::PreToolUseInput {
            invocation: invocation(input.invocation)?,
            step: input.step.get(),
            call_id: input.call_id.to_string(),
            tool: input.tool.to_string(),
            arguments_json: input.arguments_json,
        })
        .await
        .map_err(error)?;
        match action {
            wit::PreToolUseAction::Unchanged => Ok(native::PreToolUseAction::Unchanged),
            wit::PreToolUseAction::Block(reason) => Ok(native::PreToolUseAction::Block { reason }),
            wit::PreToolUseAction::Rewrite(_) => Err(native::HandlerError::Failed {
                message: "hosted hooks cannot change a tool call".to_owned(),
            }),
        }
    }
}

fn disposition(value: Disposition) -> wit::Disposition {
    match value {
        Disposition::Completed => wit::Disposition::Completed,
        Disposition::LengthLimited => wit::Disposition::LengthLimited,
        Disposition::Interrupted => wit::Disposition::Interrupted,
        Disposition::ProviderFailure => wit::Disposition::ProviderFailure,
        Disposition::InvalidCompletion => wit::Disposition::InvalidCompletion,
    }
}

#[async_trait]
impl native::StopHandler for Bridge {
    async fn run(&self, input: native::StopInput) -> Result<native::StopAction, native::HandlerError> {
        let action = hosted_hooks::stop(wit::StopInput {
            invocation: invocation(input.invocation)?,
            step: input.step.get(),
            assistant_text: input.assistant_text,
            provider_disposition: disposition(input.provider_disposition),
            can_continue: input.can_continue,
        })
        .await
        .map_err(error)?;
        Ok(match action {
            wit::StopAction::Allow => native::StopAction::Allow,
            wit::StopAction::ContinueOnce(context) => native::StopAction::ContinueOnce { context },
        })
    }
}

#[async_trait]
impl native::PostTurnEndHandler for Bridge {
    async fn run(&self, input: native::PostTurnEndInput) -> Result<(), native::HandlerError> {
        hosted_hooks::post_turn_end(wit::PostTurnEndInput {
            invocation: invocation(input.invocation)?,
            outcome: match input.outcome {
                TurnPresentationOutcome::Completed => wit::TurnPresentationOutcome::Completed,
                TurnPresentationOutcome::Interrupted => wit::TurnPresentationOutcome::Interrupted,
                TurnPresentationOutcome::Failed => wit::TurnPresentationOutcome::Failed,
                TurnPresentationOutcome::Paused => wit::TurnPresentationOutcome::Paused,
            },
            provider_disposition: input.provider_disposition.map(disposition),
        })
        .await
        .map_err(error)
    }
}
