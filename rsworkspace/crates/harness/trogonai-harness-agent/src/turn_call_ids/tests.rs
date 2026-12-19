use super::*;
use trogonai_harness_types::{ModelId, ProviderId, ToolName, ToolStatus};

fn id(value: &str) -> ToolCallId {
    ToolCallId::new(value).expect("a call id")
}

fn name() -> ToolName {
    ToolName::new("read_file").expect("a tool name")
}

fn call(value: &str) -> ToolCall {
    ToolCall::local(id(value), name(), "{}".to_owned())
}

fn source() -> ProviderSelection {
    ProviderSelection {
        provider: ProviderId::Gateway,
        model: ModelId::new("model").expect("a model"),
    }
}

fn answered(ids: &[&str]) -> TurnCallIds {
    let messages: Vec<Message> = ids
        .iter()
        .map(|value| Message::tool_result(id(value), name(), "read it", ToolStatus::Success))
        .collect();
    TurnCallIds::of(&messages)
}

#[test]
fn a_call_with_an_id_of_its_own_is_left_alone() {
    let mut calls = vec![call("call_1")];
    answered(&["call_0"]).claim(&mut calls, &source());
    assert_eq!(calls, [call("call_1")]);
}

#[test]
fn a_taken_id_is_renamed_and_the_providers_is_kept() {
    let mut calls = vec![call("call_0").announced_as(id("call_0")), call("call_1")];
    answered(&["call_0", "call_0-r2"]).claim(&mut calls, &source());

    assert_eq!(calls[0].id, id("call_0-r3"));
    assert_eq!(calls[0].provisional_id, Some(id("call_0-r3")));
    assert_eq!(calls[0].wire_id(), &id("call_0"));
    assert_eq!(
        calls[0].issued_as.as_ref().map(|issued| &issued.source),
        Some(&source())
    );
    assert_eq!(calls[1], call("call_1"));
}

#[test]
fn an_unanswered_call_does_not_take_its_id() {
    let turn = [Message::assistant(None, vec![call("call_0")])];
    assert_eq!(TurnCallIds::of(&turn).renamed(&id("call_0")), None);
}

#[test]
fn two_calls_of_one_answer_sharing_an_id_still_share_it() {
    let mut calls = vec![call("call_0"), call("call_0")];
    answered(&["call_0"]).claim(&mut calls, &source());
    assert_eq!(calls[0].id, calls[1].id);
}

#[test]
fn a_call_the_provider_ran_keeps_its_id() {
    let ran = ToolCall::provider_executed(id("call_0"), name(), "{}".to_owned(), "found".to_owned());
    let mut calls = vec![ran.clone()];
    answered(&["call_0"]).claim(&mut calls, &source());
    assert_eq!(calls, [ran]);
}

#[test]
fn a_new_id_fits_what_a_record_can_hold() {
    let longest = format!("{}é", "a".repeat(MAX_CONVERSATION_IDENTITY_BYTES - 2));
    let renamed = answered(&[&longest]).renamed(&id(&longest)).expect("a new id");
    assert!(renamed.as_str().len() <= MAX_CONVERSATION_IDENTITY_BYTES);
    assert!(renamed.as_str().ends_with("a-r2"));

    let unstorable = "a".repeat(MAX_CONVERSATION_IDENTITY_BYTES + 1);
    assert_eq!(answered(&[&unstorable]).renamed(&id(&unstorable)), None);
}
