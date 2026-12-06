use trogonai_harness_permissions::prompt::PromptAnswer;

use super::*;
use crate::wire::v1::permission_request_params;
use crate::wire::v1::requests::parse_permission_decision;

fn session() -> SessionId {
    SessionId::new("sess_1").expect("valid session id")
}

fn call() -> ToolCallId {
    ToolCallId::new("r-call").expect("valid tool call id")
}

fn asked<'prompt>(
    session_id: &'prompt SessionId,
    tool_call_id: &'prompt ToolCallId,
    raw_input_json: &'prompt str,
) -> PermissionPrompt<'prompt> {
    PermissionPrompt {
        session_id,
        tool_call_id,
        title: "Run `ls`",
        kind: ToolCallKind::Execute,
        raw_input_json,
        parent_tool_call_id: None,
    }
}

fn parsed(prompt: &PermissionPrompt<'_>) -> serde_json::Value {
    serde_json::from_str(&permission_request_params(prompt)).expect("the params are one json object")
}

#[test]
fn the_three_offered_options_are_the_ones_the_reply_is_read_against() {
    let answers = [PromptAnswer::Once, PromptAnswer::Always, PromptAnswer::Deny];

    for (option, expected) in PermissionOption::OFFERED.into_iter().zip(answers) {
        let reply = serde_json::json!({
            "outcome": { "outcome": "selected", "optionId": option.option_id() },
        });

        assert_eq!(parse_permission_decision(&reply), Some(expected));
    }
}

#[test]
fn no_two_offered_options_answer_to_the_same_identifier() {
    let ids: Vec<&str> = PermissionOption::OFFERED
        .iter()
        .map(|option| option.option_id())
        .collect();

    assert_eq!(ids, ["allow_once", "allow_always", "reject_once"]);
}

#[test]
fn the_question_names_the_call_it_is_about() {
    let (session_id, tool_call_id) = (session(), call());
    let params = parsed(&asked(&session_id, &tool_call_id, "{}"));

    assert_eq!("sess_1", params["sessionId"]);
    assert_eq!("r-call", params["toolCall"]["toolCallId"]);
    assert_eq!("Run `ls`", params["toolCall"]["title"]);
    assert_eq!("execute", params["toolCall"]["kind"]);
}

#[test]
fn a_childs_question_names_the_call_that_delegated_it() {
    let (session_id, tool_call_id) = (session(), call());
    let parent = ToolCallId::new("call_subagent").expect("valid tool call id");
    let mut prompt = asked(&session_id, &tool_call_id, "{\"command\":\"ls\"}");
    prompt.parent_tool_call_id = Some(&parent);
    let params = parsed(&prompt);

    assert_eq!(
        "call_subagent",
        params["toolCall"]["_meta"]["trogonai"]["toolCall"]["parentToolCallId"]
    );
    assert_eq!("ls", params["toolCall"]["rawInput"]["command"]);
}

#[test]
fn a_roots_own_question_carries_no_delegation_metadata() {
    let (session_id, tool_call_id) = (session(), call());
    let params = parsed(&asked(&session_id, &tool_call_id, "{}"));

    assert!(params["toolCall"].get("_meta").is_none());
}

#[test]
fn a_call_being_asked_about_has_not_run_yet() {
    let (session_id, tool_call_id) = (session(), call());
    let params = parsed(&asked(&session_id, &tool_call_id, "{}"));

    assert_eq!("pending", params["toolCall"]["status"]);
}

#[test]
fn the_arguments_are_shown_as_the_model_wrote_them() {
    let (session_id, tool_call_id) = (session(), call());
    let params = parsed(&asked(
        &session_id,
        &tool_call_id,
        "{\"command\":\"ls -la\",\"timeout\":30}",
    ));

    assert_eq!("ls -la", params["toolCall"]["rawInput"]["command"]);
    assert_eq!(30, params["toolCall"]["rawInput"]["timeout"]);
}

#[test]
fn every_answer_the_reply_is_read_against_is_offered() {
    let (session_id, tool_call_id) = (session(), call());
    let params = parsed(&asked(&session_id, &tool_call_id, "{}"));

    let offered: Vec<&str> = params["options"]
        .as_array()
        .expect("options are a list")
        .iter()
        .map(|option| option["optionId"].as_str().expect("an option id"))
        .collect();

    assert_eq!(vec!["allow_once", "allow_always", "reject_once"], offered);
}

#[test]
fn an_option_is_offered_with_the_words_a_person_reads() {
    let (session_id, tool_call_id) = (session(), call());
    let params = parsed(&asked(&session_id, &tool_call_id, "{}"));

    assert_eq!("allow_always", params["options"][1]["optionId"]);
    assert_eq!("Allow for this session", params["options"][1]["name"]);
    assert_eq!("allow_always", params["options"][1]["kind"]);
}

#[test]
fn a_title_a_person_wrote_cannot_break_the_frame_it_travels_in() {
    let (session_id, tool_call_id) = (session(), call());
    let prompt = PermissionPrompt {
        title: "say \"hi\"\nthen stop",
        ..asked(&session_id, &tool_call_id, "{}")
    };

    assert_eq!("say \"hi\"\nthen stop", parsed(&prompt)["toolCall"]["title"]);
}
