//! Typed lifecycle hook runtime and handler contracts for direct SDK profiles.
//!
//! Profiles run with no lifecycle hooks by default. Callers that want turn
//! lifecycle observation or policy checks build a [`HookRuntime`], freeze it
//! into a [`HookRuntimeView`], and attach it explicitly through
//! [`crate::HostProfile::with_lifecycle_hooks`].
//!
//! In direct SDK sessions over the ACP prompt path, `TurnStart`,
//! `PrepareRequest`, `PreToolUse`, `Stop`, and `PostTurnEnd` fire during turns.
//! `PreToolUse` fails closed on handler errors and runs before workspace and
//! permission enforcement, so rewritten arguments remain subject to host
//! authority.

pub use trogonai_harness_contracts::hook::{
    AttentionKind, AttentionRequiredHandler, AttentionRequiredInput, CONTINUATION_PREFIX, DuplicateHandlerNameError,
    HandlerError, HandlerName, Hook, HookKind, InvalidHandlerNameError, Invocation, MAX_HANDLER_NAME_BYTES,
    MAX_HOOK_ARGUMENTS_JSON_BYTES, MAX_HOOK_CONTEXT_BYTES, MAX_HOOK_INSTRUCTIONS_BYTES, MAX_HOOK_REASON_BYTES,
    MutationDispatchError, PostTurnEndHandler, PostTurnEndInput, PreToolUseAction, PreToolUseHandler, PreToolUseInput,
    PrepareRequestAction, PrepareRequestHandler, PrepareRequestInput, Scope, ScopeKind, SessionEndHandler,
    SessionEndInput, SessionStartHandler, SessionStartInput, StopAction, StopHandler, StopInput, TurnStartHandler,
    TurnStartInput, continuation_message, join_visible_segments,
};
pub use trogonai_harness_tooling::hooks::{HookRuntime, HookRuntimeView};
