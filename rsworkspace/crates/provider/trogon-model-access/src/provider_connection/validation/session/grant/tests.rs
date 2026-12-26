use super::*;

#[test]
fn converse_admission_requires_the_exact_single_prompt_and_budget() {
    let check = |body: &[u8]| {
        PrimaryInvocation {
            id: Uuid::new_v4(),
            body,
        }
        .check_converse()
    };
    let valid = super::super::bedrock::request_body("hello", 4096).unwrap();
    assert_eq!(check(&valid).unwrap(), <[u8; 32]>::from(Sha256::digest(b"hello")));
    let original: serde_json::Value = serde_json::from_slice(&valid).unwrap();
    for (path, value) in [
        ("/inferenceConfig/maxTokens", serde_json::json!(4097)),
        ("/messages/0/role", serde_json::json!("assistant")),
        ("/messages/0/content/0/text", serde_json::json!("")),
        (
            "/messages/0/content",
            serde_json::json!([{"text":"hello"},{"text":"extra"}]),
        ),
    ] {
        let mut request = original.clone();
        *request.pointer_mut(path).unwrap() = value;
        assert!(matches!(
            check(&serde_json::to_vec(&request).unwrap()),
            Err(GrantError::Request)
        ));
    }
    let mut extra = original;
    extra["tools"] = serde_json::json!([]);
    assert!(matches!(
        check(&serde_json::to_vec(&extra).unwrap()),
        Err(GrantError::Request)
    ));
}

#[test]
fn invoke_model_admission_requires_the_exact_nova_schema_prompt_and_budget() {
    fn invocation(body: &[u8]) -> PrimaryInvocation<'_> {
        PrimaryInvocation {
            id: Uuid::new_v4(),
            body,
        }
    }
    let valid = super::super::bedrock::invoke_request_body("hello", 4096).unwrap();
    assert_eq!(
        invocation(&valid).check_invoke_model().unwrap(),
        <[u8; 32]>::from(Sha256::digest(b"hello"))
    );
    let converse = super::super::bedrock::request_body("hello", 4096).unwrap();
    assert!(matches!(
        invocation(&converse).check_invoke_model(),
        Err(GrantError::Request)
    ));
    assert!(matches!(invocation(&valid).check_converse(), Err(GrantError::Request)));
    let original: serde_json::Value = serde_json::from_slice(&valid).unwrap();
    for (path, value) in [
        ("/schemaVersion", serde_json::json!("messages-v2")),
        ("/inferenceConfig/maxTokens", serde_json::json!(4097)),
        ("/messages/0/role", serde_json::json!("assistant")),
        ("/messages/0/content/0/text", serde_json::json!("")),
    ] {
        let mut request = original.clone();
        *request.pointer_mut(path).unwrap() = value;
        assert!(matches!(
            invocation(&serde_json::to_vec(&request).unwrap()).check_invoke_model(),
            Err(GrantError::Request)
        ));
    }
    let mut extra = original;
    extra["system"] = serde_json::json!([{"text":"override"}]);
    assert!(matches!(
        invocation(&serde_json::to_vec(&extra).unwrap()).check_invoke_model(),
        Err(GrantError::Request)
    ));
}

#[test]
fn primary_text_request_rejects_ambiguous_or_unpinned_provider_options() {
    let check = |body: &[u8]| {
        PrimaryInvocation {
            id: Uuid::new_v4(),
            body,
        }
        .check_profile("pinned", true)
    };
    check(br#" {"model":"pinned","stream":true,"store":false,"input":"ok","max_output_tokens":4096}"#).unwrap();
    for invalid in [
        r#"{"model":"pinned","stream":true,"store":false,"input":"ok"}"#,
        r#"{"model":"pinned","stream":true,"store":false,"input":"ok","max_output_tokens":4097}"#,
        r#"{"model":"pinned","stream":true,"store":false,"input":"ok","max_output_tokens":0}"#,
        r#"{"model":"pinned","stream":true,"store":false,"input":"ok","max_output_tokens":4096,"max_output_tokens":4096}"#,
        r#"["pinned",true,false,"ok",4096]"#,
        r#"{"model":"pinned","stream":false,"store":false,"input":"ok","max_output_tokens":4096}"#,
        r#"{"model":"pinned","stream":true,"store":true,"input":"ok","max_output_tokens":4096}"#,
        r#"{"model":"pinned","stream":true,"store":false,"input":"","max_output_tokens":4096}"#,
        r#"{"model":"pinned","stream":true,"store":false,"input":"ok","tools":[],"max_output_tokens":4096}"#,
        r#"{"model":"pinned","stream":true,"store":false,"input":"ok","model":"other","max_output_tokens":4096}"#,
    ] {
        assert!(matches!(check(invalid.as_bytes()), Err(GrantError::Request)));
    }
    let nil = PrimaryInvocation {
        id: Uuid::nil(),
        body: b"abc",
    };
    assert!(matches!(nil.check_size(), Err(GrantError::Request)));
    let oversized = vec![0; MAX_BODY_BYTES + 1];
    let large = PrimaryInvocation {
        id: Uuid::new_v4(),
        body: &oversized,
    };
    assert!(matches!(large.check_size(), Err(GrantError::Request)));
}

#[test]
fn managed_messages_admission_requires_the_canonical_streaming_request() {
    let model = "claude-sonnet-4-6";
    let valid = crate::provider_connection::messages::encode(model, "hello", true).unwrap();
    let check = |body: &[u8]| {
        PrimaryInvocation {
            id: Uuid::from_u128(1),
            body,
        }
        .check_messages(model)
    };
    assert_eq!(check(&valid).unwrap(), <[u8; 32]>::from(Sha256::digest(b"hello")));
    for invalid in [
        serde_json::json!({"model":model,"messages":[{"role":"user","content":"hello"}],"stream":false,"max_tokens":4096}),
        serde_json::json!({"model":model,"messages":[{"role":"assistant","content":"hello"}],"stream":true,"max_tokens":4096}),
        serde_json::json!({"model":model,"messages":[{"role":"user","content":""}],"stream":true,"max_tokens":4096}),
        serde_json::json!({"model":"claude-opus-5","messages":[{"role":"user","content":"hello"}],"stream":true,"max_tokens":4096}),
    ] {
        assert!(matches!(
            check(&serde_json::to_vec(&invalid).unwrap()),
            Err(GrantError::Request)
        ));
    }
}

#[test]
fn managed_google_grant_admission_is_only_the_reviewed_public_gemini_contract() {
    let valid = crate::provider_connection::google::request_body("hello", PRIMARY_MAX_OUTPUT_TOKENS).unwrap();
    let check = |body: &[u8]| {
        PrimaryInvocation {
            id: Uuid::from_u128(1),
            body,
        }
        .check_google()
    };
    assert_eq!(check(&valid).unwrap(), <[u8; 32]>::from(Sha256::digest(b"hello")));

    let original: serde_json::Value = serde_json::from_slice(&valid).unwrap();
    for (path, value) in [
        ("/contents/0/role", serde_json::json!("model")),
        ("/contents/0/parts/0/text", serde_json::json!("")),
        (
            "/generationConfig/maxOutputTokens",
            serde_json::json!(PRIMARY_MAX_OUTPUT_TOKENS + 1),
        ),
    ] {
        let mut request = original.clone();
        *request.pointer_mut(path).unwrap() = value;
        assert!(matches!(
            check(&serde_json::to_vec(&request).unwrap()),
            Err(GrantError::Request)
        ));
    }
    let mut extra = original;
    extra["project"] = serde_json::json!("vertex-project");
    assert!(matches!(
        check(&serde_json::to_vec(&extra).unwrap()),
        Err(GrantError::Request)
    ));
}

#[test]
fn oauth_admission_requires_a_non_stored_text_request_in_the_bound_mode() {
    let model = "gpt-4.1-2025-04-14";
    let check = |stream, store, input: &str, streaming| {
        let body = serde_json::to_vec(&TextRequest {
            model,
            input,
            stream,
            store,
            max_output_tokens: PRIMARY_MAX_OUTPUT_TOKENS,
        })
        .unwrap();
        PrimaryInvocation {
            id: Uuid::from_u128(1),
            body: &body,
        }
        .check_oauth(model, PersonalProtocol::Responses, streaming)
    };
    for mode in [false, true] {
        assert_eq!(
            check(mode, false, "hello", mode).unwrap(),
            <[u8; 32]>::from(Sha256::digest(b"hello"))
        );
        assert!(check(!mode, false, "hello", mode).is_err());
        assert!(check(mode, true, "hello", mode).is_err());
        assert!(check(mode, false, " ", mode).is_err());
        assert!(check(mode, false, &"x".repeat(3073), mode).is_err());
    }
    for protocol in [PersonalProtocol::Responses, PersonalProtocol::Messages] {
        assert!(PrimaryTarget::OAuth(protocol).direct_endpoint().is_err());
        assert!(PrimaryTarget::OAuthStream(protocol).direct_endpoint().is_err());
    }
}
