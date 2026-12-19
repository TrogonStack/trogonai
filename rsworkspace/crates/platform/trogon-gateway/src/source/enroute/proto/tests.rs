use super::*;
use prost::Message;

fn varint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return out;
        }
        out.push(byte | 0x80);
    }
}

fn field(number: u64, wire_type: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = varint((number << 3) | wire_type);
    if wire_type == 2 {
        out.extend(varint(payload.len() as u64));
    }
    out.extend_from_slice(payload);
    out
}

fn bytes_field(number: u64, payload: &[u8]) -> Vec<u8> {
    field(number, 2, payload)
}

fn string_field(number: u64, value: &str) -> Vec<u8> {
    bytes_field(number, value.as_bytes())
}

/// A `pre_receive` request spelled byte by byte from `hook.proto`, independent of the structs under test.
fn wire_pre_receive(with_unknown_fields: bool) -> Vec<u8> {
    let object = |hex: &str| string_field(1, hex);
    let mut command = Vec::new();
    command.extend(string_field(1, "refs/heads/main"));
    command.extend(bytes_field(2, &object("aaaa")));
    command.extend(bytes_field(3, &object("bbbb")));
    command.extend(field(4, 0, &[1]));
    if with_unknown_fields {
        command.extend(field(99, 0, &[5]));
    }

    let mut request = Vec::new();
    request.extend(bytes_field(1, &string_field(1, "acme/widgets")));
    request.extend(string_field(2, "user-1"));
    request.extend(bytes_field(3, &command));
    request.extend(bytes_field(4, b"opaque-context"));
    request.extend(string_field(5, "ci.skip"));
    if with_unknown_fields {
        request.extend(string_field(77, "future"));
    }
    bytes_field(2, &request)
}

#[test]
fn decodes_a_pre_receive_request_from_the_wire_format() {
    let request = HookRequest::decode(wire_pre_receive(false).as_slice()).unwrap();
    let Some(hook_request::Call::PreReceive(call)) = request.call else {
        panic!("expected pre_receive");
    };
    assert_eq!(call.repo.unwrap().key, "acme/widgets");
    assert_eq!(call.actor, "user-1");
    assert_eq!(call.push_options, ["ci.skip"]);
    assert_eq!(call.commands.len(), 1);
    let command = &call.commands[0];
    assert_eq!(command.refname, "refs/heads/main");
    assert_eq!(command.old_object_id.as_ref().unwrap().hex, "aaaa");
    assert_eq!(command.new_object_id.as_ref().unwrap().hex, "bbbb");
    assert!(command.force);
}

#[test]
fn unknown_fields_and_the_context_do_not_break_decoding() {
    let request = HookRequest::decode(wire_pre_receive(true).as_slice()).unwrap();
    assert!(matches!(request.call, Some(hook_request::Call::PreReceive(_))));
}

#[test]
fn an_absent_object_id_decodes_as_unset() {
    let mut command = string_field(1, "refs/heads/new");
    command.extend(bytes_field(3, &string_field(1, "cccc")));
    let mut request = bytes_field(1, &string_field(1, "acme/widgets"));
    request.extend(bytes_field(3, &command));
    let decoded = HookRequest::decode(bytes_field(3, &request).as_slice()).unwrap();
    let Some(hook_request::Call::PostReceive(call)) = decoded.call else {
        panic!("expected post_receive");
    };
    assert!(call.commands[0].old_object_id.is_none());
    assert!(!call.commands[0].force);
}

#[test]
fn authorize_and_visible_refs_are_recognised_without_being_read() {
    let authorize = bytes_field(1, &string_field(1, "acme/widgets.git"));
    let visible = bytes_field(4, &string_field(4, "refs/heads/main"));
    assert!(matches!(
        HookRequest::decode(authorize.as_slice()).unwrap().call,
        Some(hook_request::Call::Authorize(_))
    ));
    assert!(matches!(
        HookRequest::decode(visible.as_slice()).unwrap().call,
        Some(hook_request::Call::VisibleRefs(_))
    ));
}

#[test]
fn an_empty_body_carries_no_call() {
    assert_eq!(HookRequest::decode(&[][..]).unwrap().call, None);
}

#[test]
fn invalid_utf8_in_a_string_is_a_decode_error() {
    let body = bytes_field(2, &bytes_field(2, &[0xff, 0xfe]));
    assert!(HookRequest::decode(body.as_slice()).is_err());
}

#[test]
fn a_pre_receive_answer_encodes_to_the_wire_format() {
    let response = HookResponse {
        answer: Some(hook_response::Answer::PreReceive(PreReceiveResponse {
            judgements: vec![RefJudgement {
                refname: "refs/heads/main".to_owned(),
                judgement: Judgement::Allow as i32,
                reason: String::new(),
            }],
        })),
    };
    let mut judgement = string_field(1, "refs/heads/main");
    judgement.extend(field(2, 0, &[1]));
    let expected = bytes_field(2, &bytes_field(1, &judgement));
    assert_eq!(response.encode_to_vec(), expected);
}

#[test]
fn an_empty_post_receive_answer_encodes_as_an_empty_member() {
    let response = HookResponse {
        answer: Some(hook_response::Answer::PostReceive(PostReceiveResponse::default())),
    };
    assert_eq!(response.encode_to_vec(), bytes_field(3, &[]));
}
