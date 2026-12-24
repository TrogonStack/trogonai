//! Native hook-trait bridge registered through the canonical hook runtime.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_contracts::hook as native;
use trogonai_harness_host::Tracer;
use trogonai_harness_tooling::hooks::{HookRuntime, HookRuntimeView};

use super::hook::{HookComponent, types as wit};
use trogonai_harness_types::Disposition as D;
use trogonai_harness_types::TurnPresentationOutcome as O;

struct Adapter {
    name: native::HandlerName,
    component: tokio::sync::Mutex<HookComponent>,
}

/// Registers only advertised events in the existing production hook runtime.
/// Duplicate names fail before the constructed runtime becomes visible.
pub fn runtime(components: Vec<HookComponent>, tracer: Arc<Tracer>) -> anyhow::Result<HookRuntimeView> {
    anyhow::ensure!(components.len() <= 64, "too many component hooks");
    let mut runtime = HookRuntime::new(tracer);
    for component in components {
        let events = component.events.clone();
        let adapter = Arc::new(Adapter {
            name: component.name.clone(),
            component: tokio::sync::Mutex::new(component),
        });
        for event in events {
            match event {
                wit::HookEvent::PreToolUse => runtime.register_pre_tool_use(adapter.clone())?,
                wit::HookEvent::Stop => runtime.register_stop(adapter.clone())?,
                wit::HookEvent::PostTurnEnd => runtime.register_post_turn_end(adapter.clone())?,
                wit::HookEvent::TurnStart => runtime.register_turn_start(adapter.clone())?,
                wit::HookEvent::SessionStart => runtime.register_session_start(adapter.clone())?,
                wit::HookEvent::SessionEnd => runtime.register_session_end(adapter.clone())?,
                wit::HookEvent::AttentionRequired => runtime.register_attention_required(adapter.clone())?,
                wit::HookEvent::PrepareRequest => runtime.register_prepare_request(adapter.clone())?,
            }
        }
    }
    Ok(runtime.freeze())
}
impl native::Hook for Adapter {
    fn name(&self) -> &native::HandlerName {
        &self.name
    }
}
fn error(error: impl std::fmt::Display) -> native::HandlerError {
    native::HandlerError::Failed {
        message: error.to_string(),
    }
}
fn invocation(input: native::Invocation) -> Result<wit::Invocation, native::HandlerError> {
    let kind = match input.scope.kind() {
        native::ScopeKind::Interactive => wit::ScopeKind::Interactive,
        native::ScopeKind::Ask => wit::ScopeKind::Ask,
        native::ScopeKind::Acp => wit::ScopeKind::Acp,
        native::ScopeKind::Subagent => wit::ScopeKind::Subagent(
            input
                .scope
                .ordinal()
                .ok_or_else(|| error("component hooks require a numbered subagent scope"))?,
        ),
    };
    Ok(wit::Invocation {
        scope: wit::Scope {
            kind,
            workspace_root: input
                .scope
                .workspace_root()
                .to_str()
                .ok_or_else(|| error("non-UTF8 hook workspace"))?
                .to_owned(),
            session: input.scope.session().map(ToString::to_string),
        },
        turn: input.turn.map(|turn| turn.get()),
    })
}
fn disposition(value: trogonai_harness_types::Disposition) -> wit::Disposition {
    match value {
        D::Completed => wit::Disposition::Completed,
        D::LengthLimited => wit::Disposition::LengthLimited,
        D::Interrupted => wit::Disposition::Interrupted,
        D::ProviderFailure => wit::Disposition::ProviderFailure,
        D::InvalidCompletion => wit::Disposition::InvalidCompletion,
    }
}
#[async_trait]
impl native::PreToolUseHandler for Adapter {
    async fn run(&self, input: native::PreToolUseInput) -> Result<native::PreToolUseAction, native::HandlerError> {
        let action = self
            .component
            .lock()
            .await
            .pre_tool_use(wit::PreToolUseInput {
                invocation: invocation(input.invocation)?,
                step: input.step.get(),
                call_id: input.call_id.to_string(),
                tool: input.tool.to_string(),
                arguments_json: input.arguments_json,
            })
            .await
            .map_err(error)?;
        Ok(match action {
            wit::PreToolUseAction::Unchanged => native::PreToolUseAction::Unchanged,
            wit::PreToolUseAction::Rewrite(arguments_json) => native::PreToolUseAction::Rewrite { arguments_json },
            wit::PreToolUseAction::Block(reason) => native::PreToolUseAction::Block { reason },
        })
    }
}
#[async_trait]
impl native::StopHandler for Adapter {
    async fn run(&self, input: native::StopInput) -> Result<native::StopAction, native::HandlerError> {
        let action = self
            .component
            .lock()
            .await
            .stop(wit::StopInput {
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
impl native::PostTurnEndHandler for Adapter {
    async fn run(&self, input: native::PostTurnEndInput) -> Result<(), native::HandlerError> {
        self.component
            .lock()
            .await
            .post_turn_end(wit::PostTurnEndInput {
                invocation: invocation(input.invocation)?,
                outcome: match input.outcome {
                    O::Completed => wit::TurnPresentationOutcome::Completed,
                    O::Interrupted => wit::TurnPresentationOutcome::Interrupted,
                    O::Failed => wit::TurnPresentationOutcome::Failed,
                    O::Paused => wit::TurnPresentationOutcome::Paused,
                },
                provider_disposition: input.provider_disposition.map(disposition),
            })
            .await
            .map_err(error)
    }
}
#[async_trait]
impl native::AttentionRequiredHandler for Adapter {
    async fn run(&self, input: native::AttentionRequiredInput) -> Result<(), native::HandlerError> {
        self.component
            .lock()
            .await
            .attention_required(wit::AttentionRequiredInput {
                invocation: invocation(input.invocation)?,
                kind: match input.kind {
                    native::AttentionKind::Permission => wit::AttentionKind::Permission,
                    native::AttentionKind::Question => wit::AttentionKind::Question,
                    native::AttentionKind::RouteRecovery => wit::AttentionKind::RouteRecovery,
                },
            })
            .await
            .map_err(error)
    }
}
#[async_trait]
impl native::TurnStartHandler for Adapter {
    async fn run(&self, input: native::TurnStartInput) -> Result<(), native::HandlerError> {
        self.component
            .lock()
            .await
            .turn_start(wit::TurnStartInput {
                invocation: invocation(input.invocation)?,
            })
            .await
            .map_err(error)
    }
}
#[async_trait]
impl native::SessionStartHandler for Adapter {
    async fn run(&self, input: native::SessionStartInput) -> Result<(), native::HandlerError> {
        self.component
            .lock()
            .await
            .session_start(wit::SessionStartInput {
                invocation: invocation(input.invocation)?,
                resumable: input.resumable,
            })
            .await
            .map_err(error)
    }
}
#[async_trait]
impl native::SessionEndHandler for Adapter {
    async fn run(&self, input: native::SessionEndInput) -> Result<(), native::HandlerError> {
        self.component
            .lock()
            .await
            .session_end(wit::SessionEndInput {
                invocation: invocation(input.invocation)?,
            })
            .await
            .map_err(error)
    }
}
#[async_trait]
impl native::PrepareRequestHandler for Adapter {
    async fn run(
        &self,
        input: native::PrepareRequestInput,
    ) -> Result<native::PrepareRequestAction, native::HandlerError> {
        let action = self
            .component
            .lock()
            .await
            .prepare_request(wit::PrepareRequestInput {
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
