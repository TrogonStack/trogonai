use super::*;

#[derive(Debug)]
struct Handler {
    terminal: bool,
    approval: bool,
    prompt_id: Option<u64>,
    view_active: bool,
    selected_child: Option<&'static str>,
    approval_child: Option<&'static str>,
    root_screen: bool,
    alternate_available: bool,
    root_depth: TranscriptDepth,
    child_depth: TranscriptDepth,
    modal_frames: usize,
    snapshots: usize,
    child_scroll: Option<(MouseWheel, ScrollStep)>,
    root_scroll: Option<(MouseWheel, ScrollStep)>,
    terminal_less_events: Vec<TranscriptEvent>,
    transitions: Vec<(TranscriptDepth, TranscriptDepth, TransitionRoute, TransitionTrigger)>,
}

impl Default for Handler {
    fn default() -> Self {
        Self {
            terminal: true,
            approval: false,
            prompt_id: None,
            view_active: true,
            selected_child: Some("child-one"),
            approval_child: Some("child-one"),
            root_screen: false,
            alternate_available: true,
            root_depth: TranscriptDepth::Inline,
            child_depth: TranscriptDepth::Full,
            modal_frames: 0,
            snapshots: 0,
            child_scroll: None,
            root_scroll: None,
            terminal_less_events: Vec::new(),
            transitions: Vec::new(),
        }
    }
}

impl FullTranscriptRuntimeHandler for Handler {
    type Error = &'static str;

    fn has_terminal(&self) -> bool {
        self.terminal
    }

    fn approval_active(&self) -> bool {
        self.approval
    }

    fn approval_prompt_id(&self) -> Option<u64> {
        self.prompt_id
    }

    fn child_view_active(&self) -> bool {
        self.view_active
    }

    fn child_route_id(&self) -> Option<&str> {
        self.selected_child
    }

    fn approval_child_id(&self, prompt_id: u64) -> Option<&str> {
        (prompt_id == 77).then_some(self.approval_child).flatten()
    }

    fn root_screen_active(&self) -> bool {
        self.root_screen
    }

    fn root_alternate_screen_available(&self) -> bool {
        self.alternate_available
    }

    fn root_transcript_depth(&self) -> TranscriptDepth {
        self.root_depth
    }

    fn child_transcript_depth(&self) -> TranscriptDepth {
        self.child_depth
    }

    fn set_child_transcript_depth(&mut self, depth: TranscriptDepth) -> Result<(), Self::Error> {
        self.child_depth = depth;
        Ok(())
    }

    fn open_root_transcript(&mut self) -> Result<(), Self::Error> {
        self.root_screen = true;
        self.root_depth = TranscriptDepth::Full;
        Ok(())
    }

    fn close_root_transcript(&mut self) -> Result<(), Self::Error> {
        self.root_screen = false;
        self.root_depth = TranscriptDepth::Inline;
        Ok(())
    }

    fn set_root_transcript_depth(&mut self, depth: TranscriptDepth) -> Result<(), Self::Error> {
        self.root_depth = depth;
        Ok(())
    }

    fn transition_terminal_less_projection(&mut self, event: TranscriptEvent) -> Result<(), Self::Error> {
        self.terminal_less_events.push(event);
        Ok(())
    }

    fn scroll_child_transcript(&mut self, direction: MouseWheel, step: ScrollStep) {
        self.child_scroll = Some((direction, step));
    }

    fn scroll_root_transcript(&mut self, direction: MouseWheel, step: ScrollStep) {
        self.root_scroll = Some((direction, step));
    }

    fn write_subagent_snapshot(&mut self) -> Result<(), Self::Error> {
        self.snapshots += 1;
        Ok(())
    }

    fn request_modal_frame(&mut self) {
        self.modal_frames += 1;
    }

    fn trace_depth_transition(
        &mut self,
        from: TranscriptDepth,
        to: TranscriptDepth,
        route: TransitionRoute,
        trigger: TransitionTrigger,
    ) {
        self.transitions.push((from, to, route, trigger));
    }
}

#[test]
fn full_transcript_owns_raw_semantic_and_remapped_redraw() {
    let mut handler = Handler::default();

    assert!(FullTranscriptRuntime::route_byte(&mut handler, 12).unwrap());
    assert!(
        FullTranscriptRuntime::route_action(&mut handler, InputAction::ComposerShortcut(ShortcutAction::Redraw),)
            .unwrap()
    );
    assert!(FullTranscriptRuntime::route_action(&mut handler, InputAction::RemappedByte(12)).unwrap());
    assert_eq!(handler.child_depth, TranscriptDepth::Full);
    assert_eq!(handler.modal_frames, 0);
}

#[test]
fn selected_child_approval_owns_toggle_ahead_of_transcript_depth() {
    let mut handler = Handler {
        approval: true,
        prompt_id: Some(77),
        ..Handler::default()
    };

    assert!(!FullTranscriptRuntime::route_action(&mut handler, InputAction::ToggleFullTranscript,).unwrap());
    assert_eq!(handler.child_depth, TranscriptDepth::Full);
    assert!(handler.approval);
}

#[test]
fn approval_for_another_child_does_not_steal_selected_child_input() {
    let mut handler = Handler {
        approval: true,
        prompt_id: Some(77),
        approval_child: Some("child-two"),
        ..Handler::default()
    };

    assert!(!FullTranscriptRuntime::approval_owns_current_surface(&handler));
    handler.approval_child = Some("child-one");
    assert!(FullTranscriptRuntime::approval_owns_current_surface(&handler));
}

#[test]
fn child_navigation_close_scroll_and_manager_snapshot_route_to_child() {
    let mut handler = Handler::default();

    assert!(FullTranscriptRuntime::route_action(&mut handler, InputAction::CursorRight).unwrap());
    assert_eq!(handler.child_depth, TranscriptDepth::Full);
    assert!(FullTranscriptRuntime::route_action(&mut handler, InputAction::MouseWheel(MouseWheel::Up),).unwrap());
    assert_eq!(handler.child_scroll, Some((MouseWheel::Up, ScrollStep::Wheel)));
    assert!(FullTranscriptRuntime::route_byte(&mut handler, 24).unwrap());
    assert_eq!(handler.snapshots, 1);
    assert!(FullTranscriptRuntime::route_action(&mut handler, InputAction::Escape).unwrap());
    assert_eq!(handler.child_depth, TranscriptDepth::Inline);
    assert_eq!(handler.modal_frames, 2);
}

#[test]
fn root_open_depth_navigation_and_close_preserve_frame_boundaries() {
    let mut handler = Handler {
        view_active: false,
        selected_child: None,
        ..Handler::default()
    };

    assert!(FullTranscriptRuntime::route_composer_action(&mut handler, InputAction::ToggleFullTranscript,).unwrap());
    assert_eq!(handler.root_depth, TranscriptDepth::Full);
    assert_eq!(handler.modal_frames, 1);

    assert!(FullTranscriptRuntime::route_action(&mut handler, InputAction::CursorRight).unwrap());
    assert_eq!(handler.root_depth, TranscriptDepth::Full);
    assert_eq!(handler.modal_frames, 1);

    assert!(FullTranscriptRuntime::route_action(&mut handler, InputAction::PageDown).unwrap());
    assert_eq!(handler.root_scroll, Some((MouseWheel::Down, ScrollStep::Page)));
    assert_eq!(handler.modal_frames, 2);

    assert!(FullTranscriptRuntime::route_action(&mut handler, InputAction::RemappedByte(3)).unwrap());
    assert_eq!(handler.root_depth, TranscriptDepth::Inline);
    assert_eq!(handler.modal_frames, 2);
}

#[test]
fn root_open_is_blocked_by_approval_or_another_alternate_screen() {
    for (approval, alternate_available) in [(true, true), (false, false)] {
        let mut handler = Handler {
            approval,
            view_active: false,
            selected_child: None,
            alternate_available,
            ..Handler::default()
        };

        assert!(
            FullTranscriptRuntime::route_composer_action(&mut handler, InputAction::ToggleFullTranscript,).unwrap()
        );
        assert_eq!(handler.root_depth, TranscriptDepth::Inline);
        assert_eq!(handler.modal_frames, 0);
    }
}

#[test]
fn terminal_less_composer_toggle_uses_projection_hook_but_owns_no_raw_input() {
    let mut handler = Handler {
        terminal: false,
        view_active: false,
        selected_child: None,
        ..Handler::default()
    };

    assert!(!FullTranscriptRuntime::route_byte(&mut handler, 12).unwrap());
    assert!(FullTranscriptRuntime::route_composer_action(&mut handler, InputAction::ToggleFullTranscript,).unwrap());
    assert_eq!(handler.terminal_less_events, vec![TranscriptEvent::Toggle]);
    assert_eq!(handler.modal_frames, 0);
}
