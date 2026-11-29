use trogonai_harness_gateway::{GatewayMetadata, ModelFeatures, Reasoning, ReasoningEfforts};
use trogonai_harness_input::{MoveIntent, MoveKind};

use super::*;

#[test]
fn explicit_model_selection_preserves_ascii_token_rules() {
    let ExplicitModelSelectionParse::Selection(selection) =
        parse_explicit_model_selection(" \t/MODEL rust/provider-model HIGH FaSt\r\n")
    else {
        panic!("selection");
    };
    assert_eq!(selection.model.as_str(), "rust/provider-model");
    assert_eq!(selection.effort.label(), "HIGH");
    assert!(selection.fast_mode);
    assert!(selection.has_fast_mode_token);
    assert_eq!(
        parse_explicit_model_selection("/models rust/provider-model high"),
        ExplicitModelSelectionParse::None
    );
    assert_eq!(
        parse_explicit_model_selection("/model rust/provider-model high extra token"),
        ExplicitModelSelectionParse::Invalid
    );
    assert_eq!(
        parse_explicit_model_selection("/model rust/provider-model"),
        ExplicitModelSelectionParse::None
    );
}

#[test]
fn explicit_model_validation_requires_exact_effort_and_speed_shape() {
    let metadata = GatewayMetadata {
        reasoning: Reasoning::declared(true, ReasoningEfforts::new(["high".parse().unwrap()])),
        features: ModelFeatures {
            fast_mode: true,
            ..ModelFeatures::default()
        },
        ..GatewayMetadata::default()
    };
    let capabilities = Capabilities::resolve("rust/provider-model", Some(&metadata));
    let parsed = parse_explicit_model_selection("/model rust/provider-model high fast");
    assert!(matches!(
        validate_explicit_model_selection(parsed, &capabilities),
        ExplicitModelSelectionParse::Selection(_)
    ));
    assert_eq!(
        validate_explicit_model_selection(
            parse_explicit_model_selection("/model rust/provider-model high"),
            &capabilities,
        ),
        ExplicitModelSelectionParse::Invalid
    );
}

#[test]
fn queue_draft_shortcut_classification_matches_mutation_and_delete_sets() {
    let movement = ShortcutAction::Move(MoveIntent::new(MoveKind::CharacterLeft));
    assert!(!shortcut_may_mutate_queued_draft(movement));
    assert!(!shortcut_deletes_queued_draft(movement));
    assert!(shortcut_may_mutate_queued_draft(ShortcutAction::InsertNewline));
    assert!(!shortcut_deletes_queued_draft(ShortcutAction::InsertNewline));
    assert!(shortcut_deletes_queued_draft(ShortcutAction::DeleteWhitespaceWordLeft));
}

#[test]
fn resume_failures_keep_busy_and_torn_boundaries_distinct() {
    assert_eq!(
        classify_resume_failure(ResumeFailureCause::SessionBusy),
        trogonai_harness_session::ResumeFailure::OpenElsewhere
    );
    for cause in [
        ResumeFailureCause::AuthorityBoundaryUnavailable,
        ResumeFailureCause::CommitBoundaryUnavailable,
    ] {
        assert_eq!(
            classify_resume_failure(cause),
            trogonai_harness_session::ResumeFailure::BeingUpdated
        );
    }
    assert_eq!(
        classify_resume_failure(ResumeFailureCause::Other),
        trogonai_harness_session::ResumeFailure::Unavailable
    );
}
