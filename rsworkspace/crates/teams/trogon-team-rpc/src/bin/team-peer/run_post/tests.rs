use super::*;
use trogonai_proto::peers::v1alpha1::AttachmentRef;

fn operation_id() -> String {
    "a".repeat(64)
}

fn registration_json() -> String {
    format!(
        r#"{{"operation_id":"{}","operation_revision":3,"revision":7,"request_id":"post-1","text":"ship it"}}"#,
        operation_id()
    )
}

fn attachment() -> AttachmentRef {
    AttachmentRef {
        peer_id: Some("b".repeat(64)),
        connector_id: Some("c".repeat(64)),
        generation: Some(2),
    }
}

#[test]
fn reservation_line_names_only_the_binding_fields() -> Result<()> {
    let mut out = Vec::new();
    emit_reservation(&attachment(), "handoff-1", 1, &mut out)?;
    let line = String::from_utf8(out)?;
    assert!(line.ends_with('\n'));
    let document: serde_json::Value = serde_json::from_str(line.trim_end())?;
    assert_eq!(document["peer_id"], "b".repeat(64));
    assert_eq!(document["connector_id"], "c".repeat(64));
    assert_eq!(document["generation"], 2);
    assert_eq!(document["handoff_id"], "handoff-1");
    assert_eq!(document["reserved_turn"], 1);
    assert!(document.get("text").is_none());
    assert!(document.get("request_id").is_none());
    assert!(document.get("operation_id").is_none());
    assert!(document.get("credentials").is_none());
    assert!(document.get("NATS_CREDS").is_none());
    Ok(())
}

#[test]
fn reservation_line_rejects_incomplete_attachments_and_zero_turns() {
    let mut missing_peer = attachment();
    missing_peer.peer_id = None;
    assert!(emit_reservation(&missing_peer, "handoff-1", 1, Vec::new()).is_err());

    let mut zero_generation = attachment();
    zero_generation.generation = Some(0);
    assert!(emit_reservation(&zero_generation, "handoff-1", 1, Vec::new()).is_err());

    assert!(emit_reservation(&attachment(), "", 1, Vec::new()).is_err());
    assert!(emit_reservation(&attachment(), "handoff-1", 0, Vec::new()).is_err());
}

#[test]
fn registration_accepts_exact_bounded_object() -> Result<()> {
    let registration = read_registration(registration_json().as_bytes())?;
    assert_eq!(registration.operation_id, operation_id());
    assert_eq!(registration.operation_revision.get(), 3);
    assert_eq!(registration.revision.get(), 7);
    assert_eq!(registration.request_id, "post-1");
    assert_eq!(registration.text, "ship it");
    let request = post_request("shop".into(), "checkout".into(), "reviews".into(), registration);
    assert_eq!(request.project_id.value, "shop");
    assert_eq!(request.team_id.value.as_deref(), Some("checkout"));
    assert_eq!(request.channel_id.as_deref(), Some("reviews"));
    assert_eq!(request.expected_revision, Some(7));
    assert_eq!(request.request_id.as_deref(), Some("post-1"));
    assert_eq!(request.text.as_deref(), Some("ship it"));
    assert!(request.mentions.is_empty());
    assert!(request.reply_to.is_none());
    Ok(())
}

#[test]
fn registration_rejects_unknown_duplicate_array_trailing_and_oversized_input() {
    let positional = format!(r#"["{}",3,7,"post-1","ship it"]"#, operation_id());
    assert!(read_registration(positional.as_bytes()).is_err());
    let trailing = registration_json() + "{}";
    assert!(read_registration(trailing.as_bytes()).is_err());

    let duplicate = format!(
        r#"{{"operation_id":"{}","operation_id":"{}","operation_revision":3,"revision":7,"request_id":"post-1","text":"ship it"}}"#,
        operation_id(),
        "b".repeat(64)
    );
    assert!(read_registration(duplicate.as_bytes()).is_err());

    let unknown = format!(
        r#"{{"operation_id":"{}","operation_revision":3,"revision":7,"request_id":"post-1","text":"ship it","mention":"agent:quinn"}}"#,
        operation_id()
    );
    assert!(read_registration(unknown.as_bytes()).is_err());

    let zero_revision = registration_json().replace(r#""revision":7"#, r#""revision":0"#);
    assert!(read_registration(zero_revision.as_bytes()).is_err());

    let bad_operation = registration_json().replace(&operation_id(), "ABC");
    assert!(read_registration(bad_operation.as_bytes()).is_err());

    let mut oversized = registration_json().into_bytes();
    oversized.resize(MAX_REGISTRATION_BYTES as usize, b' ');
    assert!(read_registration(oversized.as_slice()).is_ok());
    oversized.push(b' ');
    assert!(read_registration(oversized.as_slice()).is_err());
}

#[test]
fn registration_rejects_blank_or_oversized_text_and_reply_fields() {
    let blank = registration_json().replace(r#""text":"ship it""#, r#""text":"  ""#);
    assert!(read_registration(blank.as_bytes()).is_err());

    let huge = registration_json().replace(r#""text":"ship it""#, &format!(r#""text":"{}""#, "x".repeat(2049)));
    assert!(read_registration(huge.as_bytes()).is_err());

    let reply = format!(
        r#"{{"operation_id":"{}","operation_revision":3,"revision":7,"request_id":"post-1","text":"ship it","reply_to":"msg-1"}}"#,
        operation_id()
    );
    assert!(read_registration(reply.as_bytes()).is_err());
}
