use super::*;

fn token() -> ProcessInstanceToken {
    format!("linux:{}:42", "a".repeat(32))
        .parse()
        .expect("a well-formed token")
}

fn identity() -> OwnerIdentity {
    OwnerIdentity::new(
        OwnerInstanceId::from_bytes([0x5a; 16]),
        ProcessId::new(77).expect("a pid"),
        token(),
    )
}

#[test]
fn an_owner_identity_reads_back_what_it_writes() {
    let text = identity().to_string();
    assert_eq!(
        text,
        format!("trogonai-process-v1/{}/77/linux:{}:42", "5a".repeat(16), "a".repeat(32))
    );
    assert_eq!(text.parse::<OwnerIdentity>(), Ok(identity()));
}

#[test]
fn text_that_only_resembles_an_owner_identity_is_refused() {
    let instance = "5a".repeat(16);
    let token = token();
    for text in [
        "trogonai-cli-terminal-host".to_owned(),
        format!("trogonai-process-v2/{instance}/77/{token}"),
        format!("trogonai-process-v1/{}/77/{token}", "5A".repeat(16)),
        format!("trogonai-process-v1/{}/77/{token}", "5a".repeat(15)),
        format!("trogonai-process-v1/{instance}/0/{token}"),
        format!("trogonai-process-v1/{instance}/-7/{token}"),
        format!("trogonai-process-v1/{instance}/+7/{token}"),
        format!("trogonai-process-v1/{instance}/77/not-a-token"),
        format!("trogonai-process-v1/{instance}/77"),
    ] {
        assert_eq!(text.parse::<OwnerIdentity>(), Err(InvalidOwnerIdentityError), "{text}");
    }
}
