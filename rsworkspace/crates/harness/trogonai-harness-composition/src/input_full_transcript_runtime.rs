//! Input routing for root and selected-child full-transcript surfaces.
//!
//! Transcript projection, child selection, terminal lifecycle, and rendering remain owned by
//! their existing crates; this module preserves the ordering-sensitive application routing
//! between them.

use trogonai_harness_input::{Action as InputAction, MouseWheel, ShortcutAction};
use trogonai_harness_output::{Depth as TranscriptDepth, Event as TranscriptEvent};

/// Whether scrolling advances by a wheel step or a viewport page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScrollStep {
    /// A mouse-wheel step.
    Wheel,
    /// A page-sized step.
    Page,
}

/// Which transcript surface changed depth.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransitionRoute {
    /// The application's primary transcript.
    Root,
    /// The selected child's transcript.
    Child,
}

/// Input that caused a transcript depth transition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TransitionTrigger {
    /// Full-transcript toggle.
    Toggle,
    /// Left navigation.
    Left,
    /// Right navigation.
    Right,
    /// Escape close.
    Escape,
    /// Interrupt close.
    Interrupt,
}

/// Application effects required by [`FullTranscriptRuntime`].
///
/// A host without terminal or subagent support therefore cannot accidentally claim those surfaces.
pub trait FullTranscriptRuntimeHandler {
    /// Error returned by a lifecycle or snapshot effect.
    type Error;

    /// Whether this application has an interactive terminal.
    fn has_terminal(&self) -> bool {
        true
    }

    /// Whether the main approval prompt is active.
    fn approval_active(&self) -> bool;

    /// Identifier of the active approval prompt.
    fn approval_prompt_id(&self) -> Option<u64>;

    /// Whether the subagent manager view is active.
    fn child_view_active(&self) -> bool {
        false
    }

    /// Selected child route, when the manager is presenting a child.
    fn child_route_id(&self) -> Option<&str> {
        None
    }

    /// Child owning the main-surface approval with `prompt_id`.
    fn approval_child_id(&self, _prompt_id: u64) -> Option<&str> {
        None
    }

    /// Whether the physical full-transcript alternate screen is active.
    fn root_screen_active(&self) -> bool {
        false
    }

    /// Whether the root may claim the alternate screen.
    fn root_alternate_screen_available(&self) -> bool {
        false
    }

    /// Current primary transcript depth.
    fn root_transcript_depth(&self) -> TranscriptDepth {
        TranscriptDepth::Inline
    }

    /// Current selected-child transcript depth.
    fn child_transcript_depth(&self) -> TranscriptDepth {
        TranscriptDepth::Inline
    }

    /// Changes the selected-child transcript depth.
    fn set_child_transcript_depth(&mut self, _depth: TranscriptDepth) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Opens the root full-transcript lifecycle at review depth.
    fn open_root_transcript(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Closes the root full-transcript lifecycle.
    fn close_root_transcript(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Changes root projection depth while its screen remains open.
    fn set_root_transcript_depth(&mut self, _depth: TranscriptDepth) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Handles a projection transition for a terminal-less application.
    fn transition_terminal_less_projection(&mut self, _event: TranscriptEvent) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Scrolls the selected child's transcript.
    fn scroll_child_transcript(&mut self, _direction: MouseWheel, _step: ScrollStep) {}

    /// Scrolls the primary transcript.
    fn scroll_root_transcript(&mut self, _direction: MouseWheel, _step: ScrollStep) {}

    /// Writes the subagent-manager snapshot, when supported.
    fn write_subagent_snapshot(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Requests a modal frame on the active render queue.
    fn request_modal_frame(&mut self);

    /// Records a depth transition.
    fn trace_depth_transition(
        &mut self,
        _from: TranscriptDepth,
        _to: TranscriptDepth,
        _route: TransitionRoute,
        _trigger: TransitionTrigger,
    ) {
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FullTranscriptKey {
    Toggle,
    Navigate(TranscriptEvent),
    Close,
    Interrupt,
    SubagentManager,
    Redraw,
    WheelScroll(MouseWheel),
    PageScroll(MouseWheel),
}

/// Ordering-sensitive full-transcript input coordinator.
#[derive(Clone, Copy, Debug, Default)]
pub struct FullTranscriptRuntime;

impl FullTranscriptRuntime {
    /// Routes a raw control byte when a full-transcript surface owns input.
    pub fn route_byte<H: FullTranscriptRuntimeHandler>(handler: &mut H, byte: u8) -> Result<bool, H::Error> {
        let Some(key) = key_for_byte(byte) else {
            return Ok(false);
        };
        if !screen_owns_input(handler) {
            return Ok(false);
        }
        route_key(handler, key)?;
        Ok(true)
    }

    /// Routes a decoded action when a full-transcript surface owns input.
    pub fn route_action<H: FullTranscriptRuntimeHandler>(
        handler: &mut H,
        action: InputAction,
    ) -> Result<bool, H::Error> {
        let Some(key) = key_for_action(action) else {
            return Ok(false);
        };
        if matches!(key, FullTranscriptKey::Toggle) && child_route_active(handler) {
            if selected_child_approval_owns_surface(handler) {
                return Ok(false);
            }
            route_key(handler, key)?;
            return Ok(true);
        }
        if !screen_owns_input(handler) {
            return Ok(false);
        }
        route_key(handler, key)?;
        Ok(true)
    }

    /// Routes a composer-level toggle before a full-transcript screen is open.
    pub fn route_composer_action<H: FullTranscriptRuntimeHandler>(
        handler: &mut H,
        action: InputAction,
    ) -> Result<bool, H::Error> {
        if !matches!(key_for_action(action), Some(FullTranscriptKey::Toggle)) {
            return Ok(false);
        }
        transition_screen(handler, TranscriptEvent::Toggle)?;
        Ok(true)
    }

    /// Whether an approval on the current route owns input ahead of transcript.
    #[must_use]
    pub fn approval_owns_current_surface(handler: &impl FullTranscriptRuntimeHandler) -> bool {
        approval_owns_current_surface(handler)
    }
}

fn screen_owns_input(handler: &impl FullTranscriptRuntimeHandler) -> bool {
    if !handler.has_terminal() || approval_owns_current_surface(handler) {
        return false;
    }
    handler.root_screen_active() || child_full_transcript_requested(handler)
}

fn approval_owns_current_surface(handler: &impl FullTranscriptRuntimeHandler) -> bool {
    if !handler.approval_active() {
        return false;
    }
    if !child_route_active(handler) {
        return true;
    }
    selected_child_approval_owns_surface(handler)
}

fn selected_child_approval_owns_surface(handler: &impl FullTranscriptRuntimeHandler) -> bool {
    if !handler.approval_active() {
        return false;
    }
    let Some(child_id) = handler.child_route_id() else {
        return false;
    };
    let Some(prompt_id) = handler.approval_prompt_id() else {
        return false;
    };
    handler.approval_child_id(prompt_id) == Some(child_id)
}

fn child_route_active(handler: &impl FullTranscriptRuntimeHandler) -> bool {
    handler.child_view_active() && handler.child_route_id().is_some()
}

fn child_full_transcript_requested(handler: &impl FullTranscriptRuntimeHandler) -> bool {
    child_route_active(handler) && handler.child_transcript_depth().active()
}

fn key_for_byte(byte: u8) -> Option<FullTranscriptKey> {
    match byte {
        3 => Some(FullTranscriptKey::Interrupt),
        12 => Some(FullTranscriptKey::Redraw),
        24 => Some(FullTranscriptKey::SubagentManager),
        _ => None,
    }
}

fn key_for_action(action: InputAction) -> Option<FullTranscriptKey> {
    match action {
        InputAction::ToggleFullTranscript => Some(FullTranscriptKey::Toggle),
        InputAction::CursorLeft => Some(FullTranscriptKey::Navigate(TranscriptEvent::Left)),
        InputAction::CursorRight => Some(FullTranscriptKey::Navigate(TranscriptEvent::Right)),
        InputAction::Escape => Some(FullTranscriptKey::Close),
        InputAction::MouseWheel(direction) => Some(FullTranscriptKey::WheelScroll(direction)),
        InputAction::PageUp => Some(FullTranscriptKey::PageScroll(MouseWheel::Up)),
        InputAction::PageDown => Some(FullTranscriptKey::PageScroll(MouseWheel::Down)),
        InputAction::ComposerShortcut(ShortcutAction::Redraw) | InputAction::RemappedByte(12) => {
            Some(FullTranscriptKey::Redraw)
        }
        InputAction::RemappedByte(3) => Some(FullTranscriptKey::Interrupt),
        InputAction::RemappedByte(24) => Some(FullTranscriptKey::SubagentManager),
        _ => None,
    }
}

fn route_key<H: FullTranscriptRuntimeHandler>(handler: &mut H, key: FullTranscriptKey) -> Result<(), H::Error> {
    match key {
        FullTranscriptKey::Toggle => transition_screen(handler, TranscriptEvent::Toggle),
        FullTranscriptKey::Navigate(event) => transition_screen(handler, event),
        FullTranscriptKey::Close => close_screen(handler, TransitionTrigger::Escape),
        FullTranscriptKey::Interrupt => close_screen(handler, TransitionTrigger::Interrupt),
        FullTranscriptKey::SubagentManager => handler.write_subagent_snapshot(),
        FullTranscriptKey::Redraw => Ok(()),
        FullTranscriptKey::WheelScroll(direction) => {
            scroll(handler, direction, ScrollStep::Wheel);
            Ok(())
        }
        FullTranscriptKey::PageScroll(direction) => {
            scroll(handler, direction, ScrollStep::Page);
            Ok(())
        }
    }
}

fn transition_screen<H: FullTranscriptRuntimeHandler>(handler: &mut H, event: TranscriptEvent) -> Result<(), H::Error> {
    let trigger = trigger_for_event(event);
    if child_route_active(handler) {
        let from = handler.child_transcript_depth();
        let to = from.transition(event);
        if from == to {
            return Ok(());
        }
        handler.set_child_transcript_depth(to)?;
        handler.trace_depth_transition(from, to, TransitionRoute::Child, trigger);
        handler.request_modal_frame();
        return Ok(());
    }

    if !handler.has_terminal() {
        return handler.transition_terminal_less_projection(event);
    }

    let from = handler.root_transcript_depth();
    let to = from.transition(event);
    if from == to {
        return Ok(());
    }
    if matches!(from, TranscriptDepth::Inline) {
        if !handler.root_alternate_screen_available() || handler.approval_active() {
            return Ok(());
        }
        handler.open_root_transcript()?;
        handler.request_modal_frame();
    } else if matches!(to, TranscriptDepth::Inline) {
        handler.close_root_transcript()?;
    } else {
        handler.set_root_transcript_depth(to)?;
        handler.request_modal_frame();
    }
    handler.trace_depth_transition(from, to, TransitionRoute::Root, trigger);
    Ok(())
}

fn close_screen<H: FullTranscriptRuntimeHandler>(handler: &mut H, trigger: TransitionTrigger) -> Result<(), H::Error> {
    if child_route_active(handler) {
        let from = handler.child_transcript_depth();
        handler.set_child_transcript_depth(TranscriptDepth::Inline)?;
        handler.trace_depth_transition(from, TranscriptDepth::Inline, TransitionRoute::Child, trigger);
        handler.request_modal_frame();
        return Ok(());
    }
    if !handler.has_terminal() {
        return Ok(());
    }
    let from = handler.root_transcript_depth();
    if !from.active() {
        return Ok(());
    }
    handler.close_root_transcript()?;
    handler.trace_depth_transition(from, TranscriptDepth::Inline, TransitionRoute::Root, trigger);
    Ok(())
}

fn scroll(handler: &mut impl FullTranscriptRuntimeHandler, direction: MouseWheel, step: ScrollStep) {
    if child_route_active(handler) {
        handler.scroll_child_transcript(direction, step);
    } else {
        handler.scroll_root_transcript(direction, step);
    }
    handler.request_modal_frame();
}

const fn trigger_for_event(event: TranscriptEvent) -> TransitionTrigger {
    match event {
        TranscriptEvent::Toggle => TransitionTrigger::Toggle,
        TranscriptEvent::Left => TransitionTrigger::Left,
        TranscriptEvent::Right => TransitionTrigger::Right,
    }
}

#[cfg(test)]
#[path = "input_full_transcript_runtime_tests.rs"]
mod tests;
