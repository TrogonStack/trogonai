use super::*;
use trogonai_harness_types::{StepId, TurnId, TurnPhase, TurnPhaseUpdate};

#[test]
fn ui_commands_and_rendered_copies_never_enter_the_observation_stream() {
    for event in [
        WorkerEvent::OpenModelPicker,
        WorkerEvent::RestoreFailedPrompt("retry".into()),
        WorkerEvent::AssistantPresentation(Box::new(trogonai_harness_text::markdown_stream::Event::Text(
            "rendered".into(),
        ))),
    ] {
        assert_eq!(project_worker_event(&event), None);
    }
    let source = TextEmission::AssistantSource("**original**\n".into());
    assert_eq!(
        project_text(&source),
        Some(SessionEvent::TextChunk {
            origin: TextOrigin::Assistant,
            text: "**original**\n".into()
        })
    );
    assert_eq!(project_text(&TextEmission::AssistantRendered("original".into())), None);
}

#[test]
fn worker_phase_keeps_runtime_step_ordering() {
    let event = WorkerEvent::TurnPhaseUpdate(TurnPhaseUpdate {
        turn_id: TurnId::new(2),
        step_id: StepId::new(3),
        phase: TurnPhase::Running,
    });
    assert_eq!(
        project_worker_event(&event),
        Some(SessionEvent::TurnPhase {
            step_id: StepId::new(3),
            phase: TurnPhase::Running
        })
    );
}
