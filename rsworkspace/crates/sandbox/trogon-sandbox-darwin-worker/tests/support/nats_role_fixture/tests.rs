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

#[test]
fn role_password_requires_letter_prefix_for_nats_environment_parser() {
    for value in ["7".repeat(32), format!("1e{}", "7".repeat(32))] {
        assert!(super::role_password(value).is_err());
    }
    assert!(super::role_password(format!("p{}", "7".repeat(32))).is_ok());
}

#[test]
fn subject_grants_reject_all_ascii_control_bytes() {
    for byte in (0..=31).chain(std::iter::once(127)) {
        let subject = format!("sandbox.{}event", char::from(byte));
        assert!(super::subjects(&[subject]).is_err(), "accepted control byte {byte}");
    }
}

#[test]
fn policy_read_stops_after_size_limit_plus_one() -> anyhow::Result<()> {
    struct Counted(std::rc::Rc<std::cell::Cell<usize>>);
    impl std::io::Read for Counted {
        fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
            let remaining = 262_144 - self.0.get();
            let length = remaining.min(bytes.len());
            bytes[..length].fill(b'x');
            self.0.set(self.0.get() + length);
            Ok(length)
        }
    }
    let count = std::rc::Rc::new(std::cell::Cell::new(0));
    assert!(super::read_policy(Counted(count.clone())).is_err());
    assert_eq!(count.get(), 131_073);
    assert!(super::read_policy(&b""[..]).is_err());
    assert_eq!(super::read_policy(&b"{}"[..])?, b"{}");
    assert!(super::read_policy(&vec![b'x'; 131_072][..]).is_ok());
    Ok(())
}
