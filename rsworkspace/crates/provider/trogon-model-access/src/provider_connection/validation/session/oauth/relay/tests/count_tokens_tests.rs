use super::*;

fn setup(
    reply: Option<RelayFetchResponse>,
) -> (
    OAuthRelay,
    RelayConfirmationKey,
    mpsc::UnboundedReceiver<SignedRelayRequest>,
) {
    let (requests, received) = mpsc::unbounded_channel();
    let key = RelayConfirmationKey::from_seed([7; 32]).unwrap();
    let relay = OAuthRelay::with_transport(
        ORIGIN.to_owned(),
        key.clone(),
        grant(),
        binding_id(),
        SystemTime::now() + MAX_LIFETIME,
        RecordingTransport { requests, reply },
    )
    .unwrap();
    (relay, key, received)
}

#[tokio::test]
async fn signs_a_finite_count_for_one_exact_user_prompt() {
    let reply = RelayFetchResponse::new(200, headers(), br#"{"input_tokens":42}"#.to_vec());
    let (relay, key, mut received) = setup(Some(reply));
    let id = Uuid::from_u128(3);
    let suffix = "quoted \"user\"\n";
    let prompt = format!("{}{suffix}", "a".repeat(MAX_TURN_PROMPT_BYTES - suffix.len()));
    assert_eq!(relay.count_tokens(id, CLAUDE, &prompt).await, Ok(42));
    let signed = received.try_recv().unwrap();
    assert!(received.is_empty());
    assert_eq!(signed.method(), "POST");
    assert_eq!(
        signed.url(),
        format!("{ORIGIN}/v1/connection-proxy/v1/messages/count_tokens")
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(signed.body()).unwrap(),
        serde_json::json!({"model": CLAUDE, "messages": [{"role":"user", "content":prompt}]})
    );
    let header = |name: &str| {
        signed
            .headers()
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    assert!(header("authorization").is_none());
    for (name, value) in [
        ("accept", "application/json"),
        ("content-type", "application/json"),
        ("anthropic-version", "2023-06-01"),
    ] {
        assert_eq!(header(name), Some(value));
        assert!(header("signature-input").unwrap().contains(&format!("\"{name}\"")));
    }
    let mut binding = binding();
    binding.transport_profile = HttpTransportProfile::ModelSseHttpsV1.into();
    assert_admitted(&signed, binding, &key, relay.expires_at, id).await;
}

#[tokio::test]
async fn rejects_invalid_counts_before_dispatch_and_never_retries_uncertain_delivery() {
    let (mut relay, _, received) = setup(None);
    let id = Uuid::from_u128(4);
    let oversized = "é".repeat(MAX_TURN_PROMPT_BYTES / 2 + 1);
    for (id, model, text) in [
        (Uuid::nil(), CLAUDE, "hello"),
        (id, MODEL, "hello"),
        (id, "claude-sonnet-4-5", "hello"),
        (id, CLAUDE, ""),
        (id, CLAUDE, " \n\t"),
        (id, CLAUDE, oversized.as_str()),
    ] {
        assert_eq!(relay.count_tokens(id, model, text).await, Err(RelayError::Request));
    }
    assert!(received.is_empty());
    assert_eq!(
        relay.count_tokens(id, CLAUDE, "x").await,
        Err(RelayError::OutcomeUnknown)
    );
    assert_eq!(received.len(), 1);
    relay.expires_at = UNIX_EPOCH;
    assert_eq!(relay.count_tokens(id, CLAUDE, "x").await, Err(RelayError::Expired));
    assert_eq!(received.len(), 1);
}

#[test]
fn requires_exactly_one_nonnegative_integer_from_confirmed_upstream_json() {
    let parse = |body: &str| response::input_tokens(RelayFetchResponse::new(200, headers(), body.as_bytes().to_vec()));
    assert_eq!(parse(r#"{"input_tokens":0}"#), Ok(0));
    for body in [
        r#"{}"#,
        r#"[1]"#,
        r#"{"input_tokens":"1"}"#,
        r#"{"input_tokens":-1}"#,
        r#"{"input_tokens":18446744073709551616}"#,
        r#"{"input_tokens":2.0}"#,
        r#"{"input_tokens":null}"#,
        r#"{"input_tokens":1,"input_tokens":2}"#,
        r#"{"input_tokens":1,"error":"upstream detail"}"#,
        r#"{"input_tokens":1}{}"#,
        r#"{"input_tokens":1"#,
    ] {
        assert_eq!(parse(body), Err(RelayError::Response));
    }
}
