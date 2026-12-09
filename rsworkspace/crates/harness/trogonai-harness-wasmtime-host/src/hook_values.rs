//! Validation of values crossing the hook boundary.
//!
//! These functions are what a role adapter runs before it trusts a
//! registration or a scope the guest described. The hook worlds themselves
//! are linked by [`crate::component_roles::hook`].

use std::collections::BTreeSet;

use trogonai_harness_contracts::{
    HandlerName, MAX_HOOK_ARGUMENTS_JSON_BYTES, MAX_HOOK_REASON_BYTES, PreToolUseAction, Scope,
};
use trogonai_harness_types::{SessionId, ToolCallId, ToolName, TurnId};

#[allow(missing_docs)]
mod bindings;

use bindings::trogonstack::trogonai_hook::types::{
    HookEvent as WitHookEvent, PreToolUseAction as WitPreToolUseAction, PreToolUseInput as WitPreToolUseInput,
    Registration, Scope as WitScope, ScopeKind,
};

use crate::HookEvent;

/// Why a hook value cannot enter the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HookValueError {
    /// The handler name is empty, too long, or uses an unsupported byte.
    Name,
    /// The registration advertises no event, or the same event twice.
    Events,
    /// The workspace root is empty or contains a control character.
    Workspace,
    /// The session identifier is not a single opaque segment.
    Session,
    /// The tool-call identifier is empty.
    Call,
    /// The tool name is empty.
    Tool,
    /// A reason or rewritten argument document exceeds its host limit.
    Length,
}

/// A registration the host can store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedRegistration {
    /// The handler's name.
    pub name: HandlerName,
    /// The events it advertised, in order, with duplicates removed by refusal.
    pub events: Vec<HookEvent>,
}

/// Accepts a complete registration, or refuses it before any event is added.
pub fn registration_from_wit(value: &Registration) -> Result<ValidatedRegistration, HookValueError> {
    let name = HandlerName::new(value.name.clone()).map_err(|_| HookValueError::Name)?;
    if value.events.is_empty() {
        return Err(HookValueError::Events);
    }
    let mut seen = BTreeSet::new();
    let mut events = Vec::with_capacity(value.events.len());
    for event in &value.events {
        let event = hook_event(event);
        if !seen.insert(event_key(event)) {
            return Err(HookValueError::Events);
        }
        events.push(event);
    }
    Ok(ValidatedRegistration { name, events })
}

/// Accepts a scope, including a numbered subagent, or refuses a bad root or session.
pub fn scope_from_wit(value: &WitScope) -> Result<Scope, HookValueError> {
    if value.workspace_root.is_empty() || value.workspace_root.chars().any(char::is_control) {
        return Err(HookValueError::Workspace);
    }
    let scope = match value.kind {
        ScopeKind::Interactive => Scope::interactive(value.workspace_root.clone()),
        ScopeKind::Ask => Scope::ask(value.workspace_root.clone()),
        ScopeKind::Acp => Scope::acp(value.workspace_root.clone()),
        ScopeKind::Subagent(ordinal) => Scope::subagent(value.workspace_root.clone()).numbered(ordinal),
    };
    let Some(session) = value.session.as_deref() else {
        return Ok(scope);
    };
    let session = SessionId::new(session).map_err(|_| HookValueError::Session)?;
    Ok(scope.in_session(session))
}

/// A pre-tool-use firing the host can trust.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedPreToolUse {
    /// Where the firing happens.
    pub scope: Scope,
    /// The turn, when one is under way.
    pub turn: Option<TurnId>,
    /// The model's tool-call identity.
    pub call: ToolCallId,
    /// The tool being guarded.
    pub tool: ToolName,
    /// The argument document, within the rewrite cap.
    pub arguments_json: String,
}

/// Accepts a pre-tool-use input, or refuses a bad scope, identity, or length.
pub fn pre_tool_use_from_wit(value: &WitPreToolUseInput) -> Result<ValidatedPreToolUse, HookValueError> {
    if value.arguments_json.len() > MAX_HOOK_ARGUMENTS_JSON_BYTES {
        return Err(HookValueError::Length);
    }
    Ok(ValidatedPreToolUse {
        scope: scope_from_wit(&value.invocation.scope)?,
        turn: value.invocation.turn.map(TurnId::new),
        call: ToolCallId::new(value.call_id.clone()).map_err(|_| HookValueError::Call)?,
        tool: ToolName::new(value.tool.clone()).map_err(|_| HookValueError::Tool)?,
        arguments_json: value.arguments_json.clone(),
    })
}

/// Accepts a pre-tool-use action, or refuses a reason or rewrite past its cap.
pub fn pre_tool_action_from_wit(value: &WitPreToolUseAction) -> Result<PreToolUseAction, HookValueError> {
    Ok(match value {
        WitPreToolUseAction::Unchanged => PreToolUseAction::Unchanged,
        WitPreToolUseAction::Rewrite(arguments_json) => {
            if arguments_json.len() > MAX_HOOK_ARGUMENTS_JSON_BYTES {
                return Err(HookValueError::Length);
            }
            PreToolUseAction::Rewrite {
                arguments_json: arguments_json.clone(),
            }
        }
        WitPreToolUseAction::Block(reason) => {
            if reason.len() > MAX_HOOK_REASON_BYTES {
                return Err(HookValueError::Length);
            }
            PreToolUseAction::Block { reason: reason.clone() }
        }
    })
}

fn hook_event(event: &WitHookEvent) -> HookEvent {
    match event {
        WitHookEvent::PreToolUse => HookEvent::PreToolUse,
        WitHookEvent::Stop => HookEvent::Stop,
        WitHookEvent::PostTurnEnd => HookEvent::PostTurnEnd,
        WitHookEvent::AttentionRequired => HookEvent::AttentionRequired,
        WitHookEvent::TurnStart => HookEvent::TurnStart,
        WitHookEvent::SessionStart => HookEvent::SessionStart,
        WitHookEvent::SessionEnd => HookEvent::SessionEnd,
        WitHookEvent::PrepareRequest => HookEvent::PrepareRequest,
    }
}

fn event_key(event: HookEvent) -> u8 {
    match event {
        HookEvent::PreToolUse => 0,
        HookEvent::Stop => 1,
        HookEvent::PostTurnEnd => 2,
        HookEvent::AttentionRequired => 3,
        HookEvent::TurnStart => 4,
        HookEvent::SessionStart => 5,
        HookEvent::SessionEnd => 6,
        HookEvent::PrepareRequest => 7,
    }
}

#[cfg(test)]
mod tests;
