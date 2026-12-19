use uuid::Uuid;

use super::*;

fn request() -> Request {
    Request {
        parent_node_id: "project-a".into(),
        connection_id: "connection-1".into(),
        expected_revision: 7,
        command_id: Uuid::new_v4().to_string(),
        validation_id: "0123456789abcdef".repeat(4),
    }
}

#[test]
fn activation_requires_a_canonical_command_revision_scope_and_receipt() {
    let request = request();
    let (command, revision, receipt) = parse(&request).unwrap();
    assert_eq!(command.to_string(), request.command_id);
    assert_eq!(revision.as_u64(), request.expected_revision);
    assert_eq!(receipt.as_str(), request.validation_id);
    for validation_id in [
        String::new(),
        "a".repeat(63),
        "a".repeat(65),
        request.validation_id.to_uppercase(),
        "g".repeat(64),
        format!("{}*", "0".repeat(63)),
    ] {
        assert!(
            parse(&Request {
                validation_id,
                ..request.clone()
            })
            .is_none()
        );
    }
    for command_id in [
        Uuid::nil().to_string(),
        Uuid::from_u128(255).to_string().to_uppercase(),
        Uuid::new_v4().simple().to_string(),
    ] {
        assert!(
            parse(&Request {
                command_id,
                ..request.clone()
            })
            .is_none()
        );
    }
    for invalid in [
        Request {
            parent_node_id: String::new(),
            ..request.clone()
        },
        Request {
            connection_id: "other.*".into(),
            ..request.clone()
        },
        Request {
            expected_revision: 0,
            ..request
        },
    ] {
        assert!(parse(&invalid).is_none());
    }
}

#[test]
fn confirmation_must_echo_the_exact_activation_and_advance_the_revision() {
    let request = request();
    let reply = Confirmation {
        parent_node_id: request.parent_node_id.clone(),
        connection_id: request.connection_id.clone(),
        command_id: request.command_id.clone(),
        validation_id: request.validation_id.clone(),
        revision: u64::MAX,
    };
    assert!(matches(&request, &reply));
    for wrong in [
        Confirmation {
            parent_node_id: "other".into(),
            ..reply.clone()
        },
        Confirmation {
            connection_id: "other".into(),
            ..reply.clone()
        },
        Confirmation {
            command_id: Uuid::new_v4().to_string(),
            ..reply.clone()
        },
        Confirmation {
            validation_id: "b".repeat(64),
            ..reply.clone()
        },
        Confirmation {
            revision: request.expected_revision,
            ..reply.clone()
        },
        Confirmation {
            revision: request.expected_revision - 1,
            ..reply
        },
    ] {
        assert!(!matches(&request, &wrong));
    }
}
