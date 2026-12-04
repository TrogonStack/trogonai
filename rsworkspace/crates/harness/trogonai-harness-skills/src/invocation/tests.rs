use super::*;
use crate::contract::SkillSource;
use crate::diagnostic::{SkillDiagnosticCause, SkillDiagnosticScope};

fn limit(max_bytes: usize) -> OutputLimit {
    OutputLimit { max_bytes }
}

fn loaded(text: &str) -> SkillExecution {
    SkillExecution::Loaded(SkillOutput {
        model_output: String::from(text),
        ..SkillOutput::default()
    })
}

fn unreadable(path: &str) -> SkillDiagnostic {
    SkillDiagnostic::new(
        path,
        SkillSource::WorkspaceShared,
        SkillDiagnosticScope::Candidate,
        SkillDiagnosticCause::Unreadable,
    )
}

#[test]
fn a_load_from_a_catalog_that_was_read_whole_is_left_exactly_as_it_was() {
    let result = attach_discovery_notice(loaded("Skill body."), None, Some(limit(4096)));
    assert_eq!(result, loaded("Skill body."));
}

#[test]
fn a_load_from_an_incomplete_catalog_tells_the_model_so_before_anything_else() {
    let result = attach_discovery_notice(
        loaded("Skill body."),
        Some(String::from("skill discovery warning: ...")),
        None,
    );
    assert_eq!(result.model_output(), format!("{DISCOVERY_MODEL_NOTICE}Skill body."));
    assert_eq!(result.diagnostic_notice(), Some("skill discovery warning: ..."));
}

#[test]
fn a_refusal_stays_a_refusal_once_the_warning_is_attached_to_it() {
    let refusal = SkillExecution::Failure(SkillOutput {
        model_output: String::from("Skill not found."),
        ..SkillOutput::default()
    });
    let result = attach_discovery_notice(refusal, Some(String::from("warning")), None);
    assert!(matches!(result, SkillExecution::Failure(_)), "{result:?}");
}

#[test]
fn a_notice_the_load_already_had_survives_the_one_about_discovery() {
    let result = attach_discovery_notice(
        SkillExecution::Loaded(SkillOutput {
            model_output: String::from("Skill body."),
            notice: Some(String::from("chunk blocked")),
            diagnostic_notice: None,
            loaded_file: None,
        }),
        Some(String::from("warning")),
        None,
    );
    assert_eq!(result.context_notice(), Some("chunk blocked"));
    assert_eq!(result.diagnostic_notice(), Some("warning"));
}

#[test]
fn the_marker_is_charged_against_the_cap_rather_than_added_on_top_of_it() {
    for max_bytes in [20usize, 53, 64, 200, 1024, 4096] {
        let result = attach_discovery_notice(
            loaded(&"body ".repeat(1000)),
            Some(String::from("warning")),
            Some(limit(max_bytes)),
        );
        let length = result.model_output().len();
        assert!(length <= max_bytes, "{max_bytes}: {length}");
    }
}

#[test]
fn a_cap_with_no_room_past_the_marker_still_carries_what_it_can_of_it() {
    let result = attach_discovery_notice(loaded("Skill body."), Some(String::from("warning")), Some(limit(20)));
    assert_eq!(result.model_output(), &DISCOVERY_MODEL_NOTICE[..20]);
}

#[test]
fn a_skill_short_enough_to_fit_beside_the_marker_is_not_cut_at_all() {
    let result = attach_discovery_notice(loaded("Skill body."), Some(String::from("warning")), Some(limit(4096)));
    assert_eq!(result.model_output(), format!("{DISCOVERY_MODEL_NOTICE}Skill body."));
}

#[test]
fn a_budget_nobody_is_sharing_is_the_whole_cap() {
    assert_eq!(primary_budget(limit(4096), false), limit(4096));
    assert_eq!(
        primary_budget(limit(4096), true),
        limit(4096 - DISCOVERY_MODEL_NOTICE.len())
    );
    assert_eq!(primary_budget(limit(20), true), limit(0));
}

#[test]
fn a_limit_the_skill_ran_into_is_told_to_the_model_and_to_the_person_both() {
    let result = context_limit_failure(String::from("<context_limit ... />"));
    assert!(matches!(result, SkillExecution::Failure(_)), "{result:?}");
    assert_eq!(result.model_output(), "<context_limit ... />");
    assert_eq!(result.context_notice(), Some("<context_limit ... />"));
    assert_eq!(result.diagnostic_notice(), None);
}

#[test]
fn nothing_is_said_about_a_discovery_that_read_everything() {
    assert_eq!(discovery_notice(&[], None, None), None);
}

#[test]
fn a_problem_this_load_found_is_said_in_the_same_breath_as_the_earlier_ones() {
    let notice = discovery_notice(
        &[unreadable("/work/.trogonai-agent/skills/one")],
        Some(unreadable("/work/.trogonai-agent/skills/two")),
        None,
    )
    .expect("two diagnostics are worth a notice");
    assert!(notice.contains("/work/.trogonai-agent/skills/one"), "{notice}");
    assert!(notice.contains("/work/.trogonai-agent/skills/two"), "{notice}");
}

#[test]
fn a_problem_only_this_load_found_is_still_worth_saying() {
    let notice = discovery_notice(&[], Some(unreadable("/work/.trogonai-agent/skills/one")), None)
        .expect("one diagnostic is worth a notice");
    assert!(notice.contains("/work/.trogonai-agent/skills/one"), "{notice}");
}

#[test]
fn taking_the_model_output_leaves_the_notices_that_were_for_the_person() {
    let result = attach_discovery_notice(loaded("Skill body."), Some(String::from("w")), None);
    assert_eq!(
        result.into_model_output(),
        format!("{DISCOVERY_MODEL_NOTICE}Skill body.")
    );
}

#[test]
fn explicit_load_rows_keep_untrusted_names_terminal_safe_and_diagnostics_verbatim() {
    let mut out = String::new();
    append_explicit_load_row(
        &mut out,
        "workflow\n\x1b[2J",
        Some("Failed\r\nAPI_KEY=private-skill-secret"),
    );
    assert!(out.contains("Could not load workflow"));
    assert!(trogonai_harness_text::is_terminal_safe(out.as_bytes()));
    assert!(!out.contains('\n'));
    assert!(!out.contains('\x1b'));
    assert!(out.contains("private-skill-secret"));
}
