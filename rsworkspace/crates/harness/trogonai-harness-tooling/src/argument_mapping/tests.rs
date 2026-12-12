use serde_json::json;

use super::*;

fn edit() -> ArgumentMapping {
    ArgumentMapping::default()
        .renaming("old_text", "old_string")
        .and_then(|mapping| mapping.renaming("new_text", "new_string"))
        .expect("a valid mapping")
}

fn declared_edit() -> ArgumentMapping {
    edit().declaring(
        ["path", "old_string", "new_string"],
        ["path", "old_string", "new_string"],
    )
}

#[test]
fn offered_names_become_the_tool_own() {
    let canonical = edit().canonical_arguments(&json!({
        "path": "a.txt",
        "old_text": "before",
        "new_text": "after",
    }));

    assert_eq!(
        canonical,
        Some(json!({ "path": "a.txt", "old_string": "before", "new_string": "after" }))
    );
}

#[test]
fn a_call_already_in_the_tool_shape_is_left_alone() {
    let own = json!({ "path": "a.txt", "old_string": "before", "new_string": "after" });

    assert_eq!(edit().canonical_arguments(&own), None);
}

#[test]
fn applying_a_mapping_twice_changes_nothing_more() {
    let mapping = edit().defaulting("replace_all", json!(false)).expect("a valid default");
    let once = mapping
        .canonical_arguments(&json!({ "path": "a.txt", "old_text": "x", "new_text": "y" }))
        .expect("rewritten");

    assert_eq!(mapping.canonical_arguments(&once), None);
}

#[test]
fn a_default_fills_only_an_argument_the_call_left_out() {
    let mapping = ArgumentMapping::default()
        .renaming("limit", "line_count")
        .and_then(|mapping| mapping.defaulting("line_count", json!(2000)))
        .expect("a valid mapping");

    assert_eq!(
        mapping.canonical_arguments(&json!({ "path": "a.txt" })),
        Some(json!({ "path": "a.txt", "line_count": 2000 }))
    );
    assert_eq!(
        mapping.canonical_arguments(&json!({ "path": "a.txt", "limit": 5 })),
        Some(json!({ "path": "a.txt", "line_count": 5 }))
    );
}

#[test]
fn an_argument_given_both_ways_is_not_rewritten_and_is_refused() {
    let both = json!({ "path": "a.txt", "old_text": "x", "old_string": "y", "new_text": "z" });

    assert_eq!(edit().canonical_arguments(&both), None);
    let refusal = edit().validate(&both).expect_err("refused");
    assert!(refusal.contains("`old_text`"), "{refusal}");
}

#[test]
fn a_declared_argument_is_accepted_in_either_shape() {
    let mapping = declared_edit();

    assert_eq!(
        mapping.validate(&json!({ "path": "a", "old_text": "x", "new_text": "y" })),
        Ok(())
    );
    assert_eq!(
        mapping.validate(&json!({ "path": "a", "old_string": "x", "new_string": "y" })),
        Ok(())
    );
}

#[test]
fn an_argument_the_tool_does_not_take_is_refused() {
    let mapping = declared_edit();
    let arguments = json!({ "path": "a", "old_text": "x", "new_text": "y", "bogus": 1 });

    assert_eq!(mapping.canonical_arguments(&arguments), None);
    assert_eq!(mapping.validate(&arguments), Err("unknown argument `bogus`".to_owned()));
}

#[test]
fn an_argument_the_tool_requires_is_named_when_it_is_missing() {
    let mapping = declared_edit();

    assert_eq!(
        mapping.validate(&json!({ "path": "a", "old_text": "x" })),
        Err("missing required argument `new_string`".to_owned())
    );
}

#[test]
fn arguments_that_are_not_an_object_are_left_to_the_tool() {
    assert_eq!(edit().canonical_arguments(&json!(["old_text"])), None);
    assert_eq!(edit().validate(&json!("old_text")), Ok(()));
}

#[test]
fn the_default_mapping_is_the_identity() {
    let mapping = ArgumentMapping::default();
    let arguments = json!({ "path": "a.txt" });

    assert!(mapping.is_identity());
    assert_eq!(mapping.canonical_arguments(&arguments), None);
    assert_eq!(mapping.validate(&arguments), Ok(()));
    assert_eq!(
        mapping.offered_text("edit_file requires old_string", "edit"),
        "edit_file requires old_string"
    );
}

#[test]
fn a_rename_that_would_chain_or_repeat_is_refused() {
    let chained = ArgumentMapping::default()
        .renaming("a", "b")
        .and_then(|mapping| mapping.renaming("b", "c"));
    let repeated = ArgumentMapping::default()
        .renaming("a", "b")
        .and_then(|mapping| mapping.renaming("c", "b"));

    assert_eq!(chained, Err(ArgumentMappingError::RenamedTwice("b".to_owned())));
    assert_eq!(repeated, Err(ArgumentMappingError::RenamedTwice("b".to_owned())));
    assert_eq!(
        ArgumentMapping::default().renaming("a", "a"),
        Err(ArgumentMappingError::RenamedToItself("a".to_owned()))
    );
}

#[test]
fn a_default_for_a_renamed_away_argument_is_refused() {
    let renamed_first = ArgumentMapping::default()
        .renaming("limit", "line_count")
        .and_then(|mapping| mapping.defaulting("limit", json!(1)));
    let defaulted_first = ArgumentMapping::default()
        .defaulting("limit", json!(1))
        .and_then(|mapping| mapping.renaming("limit", "line_count"));

    assert_eq!(
        renamed_first,
        Err(ArgumentMappingError::DefaultForRenamed("limit".to_owned()))
    );
    assert_eq!(
        defaulted_first,
        Err(ArgumentMappingError::DefaultForRenamed("limit".to_owned()))
    );
    assert_eq!(
        ArgumentMapping::default()
            .defaulting("a", json!(1))
            .and_then(|mapping| mapping.defaulting("a", json!(2))),
        Err(ArgumentMappingError::DefaultedTwice("a".to_owned()))
    );
}

#[test]
fn a_refusal_is_written_in_the_offered_names() {
    let refusal = r#"edit_file requires string field "old_string"; new_string must differ"#;

    assert_eq!(
        edit().offered_text(refusal, "edit"),
        r#"edit_file requires string field "old_text"; new_text must differ"#
    );
    assert_eq!(
        edit().standing_in_for("edit_file").offered_text(refusal, "edit"),
        r#"edit requires string field "old_text"; new_text must differ"#
    );
}

#[test]
fn naming_the_tool_stood_in_for_maps_no_argument() {
    let mapping = ArgumentMapping::default().standing_in_for("write_file");

    assert!(mapping.is_identity());
    assert_eq!(
        mapping.canonical_arguments(&json!({ "path": "a", "content": "b" })),
        None
    );
}

#[test]
fn only_whole_words_are_renamed() {
    assert_eq!(
        rename_word("old_strings old_string_v2 old_string", "old_string", "old_text"),
        "old_strings old_string_v2 old_text"
    );
    assert_eq!(
        rename_word("old_stringold_string", "old_string", "old_text"),
        "old_stringold_string"
    );
    assert_eq!(rename_word("`edit_file` failed", "edit_file", "edit"), "`edit` failed");
    assert_eq!(rename_word("anything", "", "x"), "anything");
}

#[test]
fn an_error_is_written_in_the_offered_names_but_a_denial_keeps_its_words() {
    let mapping = edit().standing_in_for("edit_file");

    let invalid = mapping.offered_error(
        ToolError::InvalidArguments(r#"edit_file requires string field "new_string""#.to_owned()),
        "edit",
    );
    let failed = mapping.offered_error(ToolError::Failed("old_string was not found".to_owned()), "edit");
    let denied = mapping.offered_error(ToolError::Denied("edit_file old_string".to_owned()), "edit");

    assert!(
        matches!(&invalid, ToolError::InvalidArguments(text) if text == r#"edit requires string field "new_text""#),
        "{invalid:?}"
    );
    assert!(
        matches!(&failed, ToolError::Failed(text) if text == "old_text was not found"),
        "{failed:?}"
    );
    assert!(
        matches!(&denied, ToolError::Denied(text) if text == "edit_file old_string"),
        "{denied:?}"
    );
}
