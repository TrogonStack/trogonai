use super::*;
use crate::tool_batch::tests::call;
use trogonai_harness_types::context_note::{ContextNote, ContextNoteKind};

fn replies(count: u64) -> NonZeroU64 {
    NonZeroU64::new(count).expect("a reply count")
}

fn reply(content: Option<&str>, call_id: &str) -> Message {
    Message::assistant(content.map(str::to_owned), vec![call(call_id, "peek_file")])
}

/// The turn's own layout: two replies, then the prompt the call answers.
fn layout() -> GatewayRequestMessages {
    GatewayRequestMessages::adopted(
        vec![
            Message::system("the system prompt"),
            Message::user("first ask"),
            reply(Some("looking"), "c1"),
            Message::user("what c1 found"),
            reply(Some("looking again"), "c2"),
            Message::user("what c2 found"),
            Message::user("second ask"),
        ],
        6,
    )
}

/// An edit of everything up to the second reply, which it ends with.
fn adopted() -> AdoptedTranscript {
    AdoptedTranscript {
        messages: vec![
            Message::system("the system prompt, edited"),
            Message::user("first ask, edited"),
            reply(Some("looking"), "c1"),
            reply(Some("looking again"), "c2"),
        ],
        replies: replies(2),
    }
}

#[test]
fn a_replay_keeps_the_edit_up_to_its_reply_and_the_layout_from_there() {
    let laid_out = layout();
    let replayed = adopted().replay(&laid_out).expect("the layout holds the reply");

    let mut expected = adopted().messages[..3].to_vec();
    expected.extend_from_slice(&laid_out.messages()[4..]);
    assert_eq!(replayed.messages(), expected);
    assert_eq!(
        replayed.messages()[replayed.current_user_message_index()],
        Message::user("second ask")
    );
}

#[test]
fn a_replay_keeps_the_layouts_copy_of_the_reply() {
    let mut messages = layout().into_messages();
    messages[4] = Message::Assistant {
        content: None,
        tool_calls: vec![call("c2", "peek_file")],
        provider_replay: None,
        standalone_response: false,
    };
    let laid_out = GatewayRequestMessages::adopted(messages.clone(), 6);

    let replayed = adopted()
        .replay(&laid_out)
        .expect("a copy recorded without its text still matches");

    assert_eq!(replayed.messages()[3], messages[4]);
}

#[test]
fn a_layout_that_no_longer_holds_the_reply_where_it_was_is_not_replayed() {
    let mut later = adopted();
    later.replies = replies(3);
    assert!(later.replay(&layout()).is_none(), "the layout holds only two replies");

    let mut other = adopted();
    other.replies = replies(1);
    assert!(
        other.replay(&layout()).is_none(),
        "the first reply made other calls than the one adopted"
    );

    let mut reworded = adopted();
    let last = reworded.messages.len() - 1;
    reworded.messages[last] = reply(Some("something else"), "c2");
    assert!(reworded.replay(&layout()).is_none(), "the reply said something else");

    let empty = AdoptedTranscript {
        messages: Vec::new(),
        replies: replies(1),
    };
    assert!(empty.replay(&layout()).is_none());
}

#[test]
fn a_prompt_before_the_reply_is_found_in_the_edit_when_the_edit_kept_it() {
    let laid_out = GatewayRequestMessages::adopted(layout().into_messages(), 1);
    let kept_prompt = AdoptedTranscript {
        messages: vec![
            Message::system("the system prompt, edited"),
            Message::user("first ask"),
            reply(Some("looking"), "c1"),
            reply(Some("looking again"), "c2"),
        ],
        replies: replies(2),
    };

    let replayed = kept_prompt.replay(&laid_out).expect("the layout holds the reply");

    assert_eq!(replayed.current_user_message_index(), 1);
}

#[test]
fn only_a_call_the_hook_replaced_leaves_a_transcript_to_adopt() {
    let completion = ProviderCompletion {
        content: Some("done".to_owned()),
        tool_calls: vec![call("c3", "peek_file")],
        ..ProviderCompletion::default()
    };
    let sent = vec![Message::system("edited"), Message::user("ask")];
    let index = ModelCallIndex {
        turn: NonZeroU64::MIN,
        step: StepId::new(1),
        call: NonZeroU64::MIN,
        attempt: NonZeroU32::MIN,
    };
    let mut hooked = HookedCall {
        call: index,
        carried: None,
        may_restore: true,
        fresh: false,
        replies: 4,
    };
    assert!(hooked.adoption(&sent, &completion).is_none());

    hooked.fresh = true;
    let transcript = hooked.adoption(&sent, &completion).expect("a replaced call is adopted");

    assert_eq!(transcript.replies, replies(5));
    assert_eq!(transcript.messages[..2], sent[..]);
    assert_eq!(transcript.messages[2], adopted_reply(&completion));
    assert!(same_reply(&transcript.messages[2], &reply(Some("done"), "c3")));
}

#[test]
fn messages_that_serialize_alike_are_the_same_request() {
    let messages = layout().into_messages();
    assert!(same_bytes(&messages, &messages.clone()));
    let mut edited = messages.clone();
    edited[0] = Message::system("edited");
    assert!(!same_bytes(&messages, &edited));
}

#[test]
fn replay_keeps_only_live_status_origins_even_when_an_imported_user_copies_the_same_text() {
    let status = ContextNote {
        kind: ContextNoteKind::StepStatus,
        sources: vec![],
        text: "runtime notice".to_owned(),
    };
    let mut history = adopted();
    let carrier = status.render();
    history.messages[1] = Message::user(carrier.clone());
    let mut messages = layout().into_messages();
    messages[5] = Message::ContextNote { note: status.clone() };
    let projected = GatewayRequestMessages::adopted(messages, 6).project_hook_statuses();
    let replayed = history.replay(&projected).unwrap();
    let (messages, statuses) = replayed.into_parts();
    assert_eq!(messages[1], Message::user(carrier.clone()));
    assert_eq!(statuses.text_at(0, &carrier), None);
    assert_eq!(messages[4], Message::user(carrier.clone()));
    assert_eq!(statuses.text_at(3, &carrier), Some("runtime notice"));

    history.messages[1] = Message::ContextNote { note: status };
    assert!(history.replay(&projected).is_none());
}

#[test]
fn history_window_forgets_superseded_edits_and_restore_points_only_at_a_cut() {
    let mut ledger = ModelCallLedger::resuming(Some(adopted()));
    ledger.sent();
    ledger.accepted(Some(layout()), &[]);
    assert!(
        ledger
            .adopted
            .as_ref()
            .and_then(|entry| entry.replay(&layout()))
            .is_some()
    );
    assert!(ledger.restored(&[]).is_some());
    ledger.history_changed();
    assert!(ledger.adopted.is_none());
    assert!(ledger.restored(&[]).is_none());
    assert_eq!(ledger.sent, 1);
    ledger.adopted(adopted());
    assert!(
        ledger
            .adopted
            .as_ref()
            .and_then(|entry| entry.replay(&layout()))
            .is_some()
    );
}

#[test]
fn history_window_a_changed_call_cannot_reanchor_an_old_edit_or_restore_point() {
    let mut ledger = ModelCallLedger::resuming(Some(adopted()));
    ledger.accepted(Some(layout()), &[]);
    assert!(ledger.replay(&layout()).is_some());
    let mut updated = layout().into_messages();
    let Message::Assistant { tool_calls, .. } = &mut updated[4] else {
        panic!("anchor")
    };
    tool_calls[0].arguments_json = r#"{"record":"edited"}"#.into();
    assert!(ledger.replay(&GatewayRequestMessages::adopted(updated, 6)).is_none());
    assert!(ledger.replay(&layout()).is_none());
    assert!(ledger.restored(&[]).is_none());
}
