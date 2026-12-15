use super::*;

fn request() -> Request {
    Request {
        parent_node_id: "project".into(),
        connection_id: "primary".into(),
        expected_revision: 3,
        turn_id: Uuid::new_v4().to_string(),
        prompt: "é".repeat(1536),
    }
}

#[test]
fn turn_requires_a_canonical_identity_and_bounded_prompt() {
    let mut valid = request();
    assert!(valid_request(&valid));
    for id in [
        Uuid::nil().to_string(),
        Uuid::from_bytes([0xff; 16]).to_string().to_uppercase(),
        Uuid::new_v4().simple().to_string(),
    ] {
        assert!(!valid_request(&Request {
            turn_id: id,
            ..valid.clone()
        }));
    }
    for connection in ["", "first.second", "wild*", "wild>", "two words", "newline\n"] {
        assert!(!valid_request(&Request {
            connection_id: connection.into(),
            ..valid.clone()
        }));
    }
    assert!(!valid_request(&Request {
        expected_revision: 0,
        ..valid.clone()
    }));
    assert!(!valid_request(&Request {
        parent_node_id: "é".repeat(129),
        ..valid.clone()
    }));
    assert!(!valid_request(&Request {
        prompt: " \t\n".into(),
        ..valid.clone()
    }));
    valid.prompt.push('!');
    assert!(!valid_request(&valid));
}

#[test]
fn reply_matches_only_the_submitted_scope_and_supported_models() {
    let turn = request();
    let mut answer = Response {
        parent_node_id: turn.parent_node_id.clone(),
        connection_id: turn.connection_id.clone(),
        expected_revision: turn.expected_revision,
        turn_id: turn.turn_id.clone(),
        model: format!("bedrock/{}", super::super::bedrock::MODEL),
        text: "é".repeat(32768),
    };
    assert!(matches(&turn, &answer));
    answer.model = "openai/gpt-4.1-2025-04-14".into();
    assert!(matches(&turn, &answer));
    for other in [
        Response {
            parent_node_id: "other".into(),
            ..answer.clone()
        },
        Response {
            connection_id: "other".into(),
            ..answer.clone()
        },
        Response {
            turn_id: Uuid::new_v4().to_string(),
            ..answer.clone()
        },
        Response {
            expected_revision: 4,
            ..answer.clone()
        },
        Response {
            model: "bedrock/other".into(),
            ..answer.clone()
        },
        Response {
            model: "openai/undated".into(),
            ..answer.clone()
        },
        Response {
            model: "gpt-4.1-2025-04-14".into(),
            ..answer.clone()
        },
        Response {
            text: "  ".into(),
            ..answer.clone()
        },
    ] {
        assert!(!matches(&turn, &other));
    }
    answer.text.push('!');
    assert!(!matches(&turn, &answer));
}
