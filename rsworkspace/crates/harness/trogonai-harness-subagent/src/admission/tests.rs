use super::*;

fn admitting() -> AdmissionInput {
    AdmissionInput::new("root", "child-1", "anthropic/claude-opus-5")
}

#[test]
fn a_turn_runs_under_the_authority_its_parent_captured() {
    let snapshot = AdmissionSnapshot::captured(AdmissionInput {
        tool_names: vec!["read_file".to_owned()],
        integration_names: vec!["github".to_owned()],
        ..admitting()
    })
    .expect("a parent, a source and a model is enough");
    assert_eq!(snapshot.parent_id.as_str(), "root");
    assert_eq!(snapshot.model.as_str(), "anthropic/claude-opus-5");
    assert_eq!(snapshot.tool_names[0].as_str(), "read_file");
    assert_eq!(snapshot.integration_names[0].as_str(), "github");
    assert_eq!(snapshot.permission_mode, PermissionMode::Yolo);
}

#[test]
fn an_id_that_could_name_somewhere_else_is_refused() {
    assert_eq!(
        AdmissionSnapshot::captured(AdmissionInput {
            parent_id: "../outside".to_owned(),
            ..admitting()
        }),
        Err(AdmissionError::InvalidAdmissionItem)
    );
    assert_eq!(
        AdmissionSnapshot::captured(AdmissionInput {
            source_id: String::new(),
            ..admitting()
        }),
        Err(AdmissionError::InvalidAdmissionItem)
    );
}

#[test]
fn a_model_nobody_could_run_is_refused_by_its_own_name() {
    assert_eq!(
        AdmissionSnapshot::captured(AdmissionInput {
            model: String::new(),
            ..admitting()
        }),
        Err(AdmissionError::InvalidModel)
    );
}

#[test]
fn more_than_a_turn_carries_is_refused_before_any_of_it_is_read() {
    assert_eq!(
        AdmissionSnapshot::captured(AdmissionInput {
            tool_names: (0..=MAX_ADMISSION_ITEMS).map(|n| n.to_string()).collect(),
            ..admitting()
        }),
        Err(AdmissionError::TooManyAdmissionItems)
    );
}

#[test]
fn a_name_that_ends_early_everywhere_it_is_written_is_refused() {
    assert_eq!(
        AdmissionSnapshot::captured(AdmissionInput {
            tool_names: vec!["read\0file".to_owned()],
            ..admitting()
        }),
        Err(AdmissionError::InvalidAdmissionItem)
    );
    assert_eq!(
        AdmissionSnapshot::captured(AdmissionInput {
            grants: vec![SessionGrant::new(
                trogonai_harness_contracts::pattern::GlobPattern::new(""),
                trogonai_harness_contracts::pattern::GlobPattern::new("**"),
            )],
            ..admitting()
        }),
        Err(AdmissionError::InvalidAdmissionItem)
    );
}
