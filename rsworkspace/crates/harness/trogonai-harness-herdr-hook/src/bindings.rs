wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:trogonai-hook/status-hook",
    generate_all,
});

use std::cell::Cell;

use exports::trogonstack::trogonai_hook::hook::Guest;
use trogonstack::trogonai_hook::multiplexer;
use trogonstack::trogonai_hook::types::*;

use crate::{Event, plan};

std::thread_local! {
    /// The next request id. Herdr matches an answer to its request by id,
    /// so one is never reused while this instance lives.
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
}

/// Only the surfaces a person watches in a pane report: a subagent's turns
/// belong to its parent, and an editor session has no pane of its own.
fn reports(invocation: &Invocation) -> bool {
    matches!(invocation.scope.kind, ScopeKind::Interactive | ScopeKind::Ask)
}

async fn tell(invocation: &Invocation, event: Event<'_>) -> Result<(), HandlerError> {
    if !reports(invocation) {
        return Ok(());
    }
    let Some(pane) = multiplexer::pane() else {
        return Ok(());
    };
    for request in plan(event) {
        let id = NEXT_ID.with(|next| next.replace(next.get().saturating_add(1)));
        // A Herdr that is missing, busy, or refusing never fails a hook,
        // and a refused report does not stop the ones after it.
        let _ = multiplexer::send(request.line(id, &pane)).await;
    }
    Ok(())
}

struct Component;

impl Guest for Component {
    fn describe() -> Registration {
        Registration {
            name: "trogonai.herdr".to_owned(),
            events: vec![
                HookEvent::SessionStart,
                HookEvent::TurnStart,
                HookEvent::AttentionRequired,
                HookEvent::PostTurnEnd,
                HookEvent::SessionEnd,
            ],
        }
    }

    async fn pre_tool_use(_input: PreToolUseInput) -> Result<PreToolUseAction, HandlerError> {
        Ok(PreToolUseAction::Unchanged)
    }

    async fn stop(_input: StopInput) -> Result<StopAction, HandlerError> {
        Ok(StopAction::Allow)
    }

    async fn prepare_request(_input: PrepareRequestInput) -> Result<PrepareRequestAction, HandlerError> {
        Ok(PrepareRequestAction::Unchanged)
    }

    async fn session_start(input: SessionStartInput) -> Result<(), HandlerError> {
        let session = input.invocation.scope.session.clone();
        tell(
            &input.invocation,
            Event::SessionStart {
                session: session.as_deref(),
                resumable: input.resumable,
            },
        )
        .await
    }

    async fn turn_start(input: TurnStartInput) -> Result<(), HandlerError> {
        tell(&input.invocation, Event::TurnStart).await
    }

    async fn attention_required(input: AttentionRequiredInput) -> Result<(), HandlerError> {
        let label = match input.kind {
            AttentionKind::Permission => "permission",
            AttentionKind::Question => "question",
            AttentionKind::RouteRecovery => "recovery",
        };
        tell(&input.invocation, Event::Attention(label)).await
    }

    async fn post_turn_end(input: PostTurnEndInput) -> Result<(), HandlerError> {
        tell(&input.invocation, Event::TurnEnd).await
    }

    async fn session_end(input: SessionEndInput) -> Result<(), HandlerError> {
        tell(&input.invocation, Event::SessionEnd).await
    }
}

export!(Component);
