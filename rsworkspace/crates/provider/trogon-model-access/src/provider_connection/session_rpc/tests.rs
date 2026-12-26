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
    for model in super::super::bedrock::MODELS {
        answer.model = format!("bedrock/{model}");
        assert!(matches(&turn, &answer), "{model}");
    }
    answer.model = "openai/gpt-4.1-2025-04-14".into();
    assert!(matches(&turn, &answer));
    answer.model = "google-gemini/gemini-2.5-flash".into();
    assert!(matches(&turn, &answer));
    answer.model = "google-vertex/gemini-2.5-flash".into();
    assert!(matches(&turn, &answer));
    for name in ["claude-sonnet-4-5-20250929", "claude-sonnet-4-6"] {
        answer.model = format!("anthropic/{name}");
        assert!(matches(&turn, &answer));
    }
    for other in [
        Response {
            model: "anthropic/claude-latest".into(),
            ..answer.clone()
        },
        Response {
            model: "anthropic/gpt-4.1-2025-04-14".into(),
            ..answer.clone()
        },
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
            model: "google-gemini/invalid".into(),
            ..answer.clone()
        },
        Response {
            model: "google-vertex/invalid".into(),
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

struct AccountLease(tokio::sync::watch::Receiver<bool>);

impl SessionAdmissionLease for AccountLease {
    type Error = std::io::Error;

    fn require_live(&self) -> Result<(), Self::Error> {
        (*self.0.borrow())
            .then_some(())
            .ok_or_else(|| std::io::ErrorKind::PermissionDenied.into())
    }

    fn deadline(&self) -> std::time::Instant {
        std::time::Instant::now() + Duration::from_secs(60)
    }

    async fn withdrawn(&self) {
        let _ = self.0.clone().wait_for(|live| !live).await;
    }
}

#[test]
fn switching_accounts_keeps_each_worker_and_approval_independent() {
    let mut turns = Turns {
        slots: BTreeMap::new(),
        stopped: CancellationToken::new(),
    };
    let (revoke, first) = tokio::sync::watch::channel(true);
    let (_owner, second) = tokio::sync::watch::channel(true);
    let second = Arc::new(AccountLease(second));
    let key = ("project".into(), "primary".into());
    turns
        .register(key.clone(), "first", Arc::new(AccountLease(first)))
        .unwrap();
    turns
        .register(("project".into(), "work".into()), "second", second.clone())
        .unwrap();
    assert!(matches!(
        turns.register(key, "duplicate", second),
        Err(SettingsError::Policy)
    ));

    let first = request();
    let other = Request {
        connection_id: "work".into(),
        ..first.clone()
    };
    let active = turns.select(&first).unwrap().worker.try_lock().unwrap();
    assert_eq!(*active, "first");
    assert!(turns.select(&first).unwrap().worker.try_lock().is_err());
    assert_eq!(*turns.select(&other).unwrap().worker.try_lock().unwrap(), "second");
    drop(active);

    revoke.send(false).unwrap();
    assert!(turns.select(&first).is_err());
    assert!(
        turns
            .select(&Request {
                parent_node_id: "foreign".into(),
                ..other.clone()
            })
            .is_err()
    );
    assert!(
        turns
            .select(&Request {
                connection_id: "unknown".into(),
                ..first
            })
            .is_err()
    );
    assert_eq!(*turns.select(&other).unwrap().worker.try_lock().unwrap(), "second");
}
