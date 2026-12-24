//! The turn-end and attention-required hook handlers that queue a
//! notification cue for [`super::AskContext::play_notification`] to play.

use std::sync::Mutex;
use std::sync::mpsc::SyncSender;

use async_trait::async_trait;
use std::io::IsTerminal as _;
use std::io::Write as _;
use trogonai_harness_background::notification::Cue;
use trogonai_harness_contracts::hook::{
    AttentionRequiredHandler, AttentionRequiredInput, HandlerError, HandlerName, Hook, PostTurnEndHandler,
    PostTurnEndInput, ScopeKind,
};
use trogonai_harness_types::lifecycle::TurnPresentationOutcome;

#[expect(
    clippy::expect_used,
    reason = "only called with the fixed handler names written below, which are valid"
)]
fn handler_name(name: &str) -> HandlerName {
    HandlerName::new(name).expect("the built-in ask notification handler names are valid")
}

/// Whether a turn in `kind` is one the person is watching from this terminal.
///
/// A subagent's turns belong to its parent, and an ACP turn's editor plays its
/// own sounds, so neither rings here.
const fn watched(kind: ScopeKind) -> bool {
    matches!(kind, ScopeKind::Ask | ScopeKind::Interactive)
}

/// The cue a finished turn plays, or `None` for an ending nobody asked to hear about.
fn cue_for_turn_end(outcome: TurnPresentationOutcome) -> Option<Cue> {
    match outcome {
        TurnPresentationOutcome::Completed => Some(Cue::Success),
        TurnPresentationOutcome::Failed => Some(Cue::Error),
        TurnPresentationOutcome::Interrupted | TurnPresentationOutcome::Paused => None,
    }
}

/// Queues a cue when a turn the person is watching finishes: a one-shot
/// `trogonai-agent ask`, or a live turn of the interactive session.
pub(super) struct TurnEndNotifier {
    name: HandlerName,
    sender: Mutex<SyncSender<Cue>>,
}

impl TurnEndNotifier {
    pub fn new(sender: SyncSender<Cue>) -> Self {
        Self {
            name: handler_name("trogonai.sound.turn_end"),
            sender: Mutex::new(sender),
        }
    }
}

impl Hook for TurnEndNotifier {
    fn name(&self) -> &HandlerName {
        &self.name
    }
}

#[async_trait]
impl PostTurnEndHandler for TurnEndNotifier {
    async fn run(&self, input: PostTurnEndInput) -> Result<(), HandlerError> {
        if !watched(input.invocation.scope.kind()) {
            return Ok(());
        }
        let Some(cue) = cue_for_turn_end(input.outcome) else {
            return Ok(());
        };
        if let Ok(sender) = self.sender.lock() {
            let _ = sender.try_send(cue);
        }
        Ok(())
    }
}

/// Queues a cue when a turn the person is watching starts waiting on them.
pub(super) struct AttentionRequiredNotifier {
    name: HandlerName,
    sender: Mutex<SyncSender<Cue>>,
}

impl AttentionRequiredNotifier {
    pub fn new(sender: SyncSender<Cue>) -> Self {
        Self {
            name: handler_name("trogonai.sound.attention_required"),
            sender: Mutex::new(sender),
        }
    }
}

impl Hook for AttentionRequiredNotifier {
    fn name(&self) -> &HandlerName {
        &self.name
    }
}

#[async_trait]
impl AttentionRequiredHandler for AttentionRequiredNotifier {
    async fn run(&self, input: AttentionRequiredInput) -> Result<(), HandlerError> {
        if !watched(input.invocation.scope.kind()) {
            return Ok(());
        }
        if let Ok(sender) = self.sender.lock() {
            let _ = sender.try_send(Cue::Success);
        }
        Ok(())
    }
}

/// Rings the terminal bell by writing the ASCII BEL byte straight to standard error.
pub(super) struct TerminalBell;

impl trogonai_harness_background::sound::Bell for TerminalBell {
    fn ring(&self) {
        let mut stderr = std::io::stderr();
        if stderr.is_terminal() {
            let _ = stderr.write_all(b"\x07");
        }
    }
}

#[cfg(test)]
mod tests;
