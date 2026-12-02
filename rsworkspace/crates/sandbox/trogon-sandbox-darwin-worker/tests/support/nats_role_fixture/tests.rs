#[test]
fn policy_rejects_unknown_top_level_fields() {
    let value = serde_json::json!({"schema":"native-nats-role-policy-v1","worker_id":"transport-worker","roles":{},"default_permissions":{}});
    assert!(serde_json::from_value::<super::Policy>(value).is_err());
}
#[test]
fn policy_rejects_patterns_covering_jetstream_api_namespace() {
    for pattern in [
        ">",
        "$JS.API.>",
        "$JS.>",
        "*.>",
        "$JS.*.>",
        "*.API.>",
        "*.*.*",
        "$JS.API.*.>",
    ] {
        assert!(
            super::subjects(&[pattern.to_owned()]).is_err(),
            "accepted broad grant {pattern}"
        );
    }
}

#[test]
fn policy_accepts_precise_bootstrap_and_role_subjects() {
    for pattern in [
        "$JS.API.STREAM.INFO.KV_sandbox-api-keys",
        "$JS.API.STREAM.CREATE.KV_sandbox-api-keys",
        "$JS.API.CONSUMER.CREATE.sandbox-audit.*",
        "$KV.sandbox-api-keys.>",
        "sandbox.worker.heartbeat.darwin_vm.*",
        "_INBOX.>",
    ] {
        assert!(
            super::subjects(&[pattern.to_owned()]).is_ok(),
            "rejected scoped grant {pattern}"
        );
    }
}

#[test]
fn policy_rejects_malformed_and_duplicate_subjects() {
    for pattern in [
        "",
        "sandbox..event",
        "sandbox.>.event",
        "sandbox.foo*",
        "sandbox. event",
        "sandbox.é",
    ] {
        assert!(super::subjects(&[pattern.to_owned()]).is_err());
    }
    assert!(super::subjects(&["sandbox.event".to_owned(), "sandbox.event".to_owned()]).is_err());
}
