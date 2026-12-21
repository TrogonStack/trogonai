use super::*;

#[test]
fn a_compaction_handoff_replaces_durable_history_and_trims_the_suffix() {
    let stable = [Message::system("stable")];
    let overlay = [Message::system("overlay")];
    let durable = [Message::user("old history")];
    let suffix = [
        Message::assistant(Some("step one".into()), Vec::new()),
        Message::user("step two"),
    ];
    let retained = [Message::user("kept tail")];
    let prompt = build_provider_prompt_for_compaction_window(
        &stable,
        &overlay,
        &durable,
        Message::user("current"),
        &suffix,
        Some("handoff summary"),
        &retained,
        1,
    );

    assert_eq!(prompt.instructions, vec![stable[0].clone(), overlay[0].clone()]);
    assert_eq!(prompt.messages.len(), 4);
    assert_eq!(prompt.messages[0].content(), Some("handoff summary"));
    assert_eq!(prompt.messages[1].content(), Some("kept tail"));
    assert_eq!(prompt.messages[2].content(), Some("current"));
    assert_eq!(prompt.messages[3].content(), Some("step two"));
}

#[test]
fn without_a_handoff_the_compaction_builder_matches_the_plain_prompt() {
    let stable = [Message::system("stable")];
    let durable = [Message::user("history")];
    let current = Message::user("current");
    let plain = build_provider_prompt(&stable, &[], &durable, current.clone(), &[]);
    let windowed = build_provider_prompt_for_compaction_window(&stable, &[], &durable, current, &[], None, &[], 0);
    assert_eq!(plain, windowed);
}

#[test]
fn a_compacted_request_keeps_the_pending_user_prompt_after_the_handoff() {
    let stable = [Message::system("stable")];
    let overlay = [Message::system("overlay")];
    let durable = [Message::user("removed history")];
    let suffix = [
        Message::assistant(Some("compacted suffix".into()), Vec::new()),
        Message::user("new suffix"),
    ];
    let retained = [Message::assistant(Some("retained tail".into()), Vec::new())];
    let projected = build_provider_prompt_with_response_language_control(
        &stable,
        &overlay,
        &durable,
        Message::user("pending prompt"),
        &suffix,
        false,
        false,
        false,
        Some("handoff"),
        &retained,
        1,
    );

    assert_eq!(projected.instructions.len(), 2);
    assert_eq!(projected.instructions[0].content(), Some("stable"));
    assert_eq!(projected.instructions[1].content(), Some("overlay"));
    assert_eq!(
        projected
            .messages
            .iter()
            .map(|message| message.content().unwrap_or(""))
            .collect::<Vec<_>>(),
        vec!["handoff", "retained tail", "pending prompt", "new suffix"]
    );
    assert_eq!(projected.current_user_index, 2);
}

#[test]
fn a_root_turn_with_enforcement_splices_response_language_control_into_the_overlay() {
    let overlay = [Message::system("overlay")];
    let projected = build_provider_prompt_with_response_language_control(
        &[],
        &overlay,
        &[],
        Message::user("prompt"),
        &[],
        true,
        true,
        false,
        None,
        &[],
        0,
    );

    assert_eq!(projected.instructions.len(), 2);
    assert_eq!(projected.instructions[0].content(), Some("overlay"));
    assert_eq!(projected.instructions[1].content(), Some(RESPONSE_LANGUAGE_CONTROL));
}

#[test]
fn a_correction_attempt_appends_the_correction_control_after_the_prompt() {
    let projected = build_provider_prompt_with_response_language_control(
        &[],
        &[],
        &[],
        Message::user("prompt"),
        &[],
        true,
        true,
        true,
        None,
        &[],
        0,
    );

    assert_eq!(projected.messages.len(), 2);
    assert_eq!(projected.messages[0].content(), Some("prompt"));
    assert_eq!(
        projected.messages[1].content(),
        Some(RESPONSE_LANGUAGE_CORRECTION_CONTROL)
    );
}
