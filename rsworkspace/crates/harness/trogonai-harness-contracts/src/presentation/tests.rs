use super::*;

fn arguments(raw: &str) -> serde_json::Value {
    serde_json::from_str(raw).expect("the fixture is valid JSON")
}

#[test]
fn every_kind_but_none_reads_exactly_one_argument() {
    let named: Vec<&'static str> = [
        LabelArgKind::Name,
        LabelArgKind::Path,
        LabelArgKind::Pattern,
        LabelArgKind::Url,
        LabelArgKind::Command,
        LabelArgKind::Description,
        LabelArgKind::Source,
        LabelArgKind::Resource,
        LabelArgKind::OldPath,
        LabelArgKind::Action,
        LabelArgKind::Query,
        LabelArgKind::Server,
        LabelArgKind::Selector,
        LabelArgKind::SessionId,
    ]
    .into_iter()
    .map(|kind| kind.argument_name().expect("a named kind names an argument"))
    .collect();

    let mut unique = named.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), named.len(), "two kinds read the same argument");
    assert_eq!(LabelArgKind::None.argument_name(), None);
}

#[test]
fn a_call_is_named_after_the_argument_its_tool_declared() {
    let presentation = CallPresentation::new(ToolActivityKind::Read).naming(LabelArgKind::Path, "a file");
    assert_eq!(
        presentation.label_value(&arguments(r#"{"path":"src/main.rs"}"#)),
        Some("src/main.rs")
    );
}

#[test]
fn a_call_that_did_not_supply_its_naming_argument_falls_back_to_the_default() {
    let presentation = CallPresentation::new(ToolActivityKind::Read).naming(LabelArgKind::Path, "a file");
    assert_eq!(presentation.label(&arguments(r#"{"other":"x"}"#)), "a file");
    assert_eq!(presentation.label_value(&arguments("{}")), None);
}

#[test]
fn an_argument_that_is_not_text_cannot_name_a_call() {
    let presentation = CallPresentation::new(ToolActivityKind::List).naming(LabelArgKind::Pattern, "everything");
    assert_eq!(presentation.label_value(&arguments(r#"{"pattern":7}"#)), None);
    assert_eq!(presentation.label(&arguments(r#"{"pattern":7}"#)), "everything");
}

#[test]
fn resource_server_and_session_id_read_the_arguments_the_contract_names() {
    let resource = CallPresentation::new(ToolActivityKind::Read).naming(LabelArgKind::Resource, "SKILL.md");
    assert_eq!(
        resource.label_value(&arguments(r#"{"resource":"docs/guide.md"}"#)),
        Some("docs/guide.md")
    );

    let server = CallPresentation::new(ToolActivityKind::Read).naming(LabelArgKind::Server, "MCP server");
    assert_eq!(
        server.label_value(&arguments(r#"{"server":"datadog"}"#)),
        Some("datadog")
    );

    let session = CallPresentation::new(ToolActivityKind::Command).naming(LabelArgKind::SessionId, "shell execution");
    assert_eq!(
        session.label_value(&arguments(r#"{"session_id":"abc123"}"#)),
        Some("abc123")
    );
}

#[test]
fn a_presentation_that_names_nothing_reads_no_argument_at_all() {
    let presentation = CallPresentation::new(ToolActivityKind::Command);
    assert_eq!(presentation.label_value(&arguments(r#"{"path":"src/main.rs"}"#)), None);
    assert_eq!(presentation.label(&arguments(r#"{"path":"src/main.rs"}"#)), "");
}

#[test]
fn arguments_that_are_not_an_object_name_nothing_rather_than_failing() {
    let presentation = CallPresentation::new(ToolActivityKind::Read).naming(LabelArgKind::Path, "a file");
    assert_eq!(presentation.label_value(&arguments("[1,2,3]")), None);
    assert_eq!(presentation.label_value(&serde_json::Value::Null), None);
}

#[test]
fn the_default_labels_are_the_ones_the_contract_defaults_to() {
    let presentation = CallPresentation::new(ToolActivityKind::Read);
    assert_eq!(presentation.action_label, "Working");
    assert_eq!(presentation.completed_action_label, "Completed");

    let relabelled = presentation.labelled("Reading", "Read");
    assert_eq!(relabelled.action_label, "Reading");
    assert_eq!(relabelled.completed_action_label, "Read");
}
