use super::*;

fn sample_manifest() -> ManifestWire {
    ManifestWire {
        schema_version: 1,
        backend_identity: "0123456789abcdef0123456789abcdef".to_owned(),
        session_name: "trogonai-0123456789abcdef0123456789abcdef".to_owned(),
        pane_id: "%1".to_owned(),
        pane_pid: "4242".to_owned(),
        pane_process_token: "macos:0123456789abcdef0123456789abcdef:1700000000:1".to_owned(),
    }
}

#[test]
fn a_manifest_round_trips_and_pins_its_exact_json_text_including_schema_version() {
    let manifest = sample_manifest();
    let text = serde_json::to_string(&manifest).expect("serializable");
    assert_eq!(
        "{\"schema_version\":1,\"backend_identity\":\"0123456789abcdef0123456789abcdef\",\
\"session_name\":\"trogonai-0123456789abcdef0123456789abcdef\",\"pane_id\":\"%1\",\
\"pane_pid\":\"4242\",\"pane_process_token\":\"macos:0123456789abcdef0123456789abcdef:1700000000:1\"}",
        text
    );

    let round_tripped: ManifestWire = serde_json::from_str(&text).expect("deserializable");
    assert_eq!(manifest, round_tripped);
}

#[test]
fn a_manifest_missing_schema_version_defaults_to_one() {
    let text = "{\"backend_identity\":\"0123456789abcdef0123456789abcdef\",\
\"session_name\":\"trogonai-0123456789abcdef0123456789abcdef\",\"pane_id\":\"%1\",\
\"pane_pid\":\"4242\",\"pane_process_token\":\"macos:0123456789abcdef0123456789abcdef:1700000000:1\"}";
    let manifest: ManifestWire = serde_json::from_str(text).expect("deserializable");
    assert_eq!(1, manifest.schema_version);
}

#[test]
fn owner_evidence_from_a_manifest_forwards_the_panes_recorded_identity() {
    let manifest = sample_manifest();
    let expected = AuthenticatedProcessIdentity {
        pid: manifest.pane_pid.clone(),
        process_token: manifest.pane_process_token.clone(),
    };
    assert_eq!(expected, OwnerEvidence::Manifest(manifest).process_identity());
}

#[test]
fn owner_evidence_from_a_live_process_identity_forwards_it_unchanged() {
    let identity = AuthenticatedProcessIdentity {
        pid: "4242".to_owned(),
        process_token: "linux:0123456789abcdef0123456789abcdef:1700000000".to_owned(),
    };
    assert_eq!(
        identity.clone(),
        OwnerEvidence::ProcessIdentity(identity).process_identity()
    );
}

#[test]
fn a_well_formed_manifest_validates_unchanged() {
    let manifest = sample_manifest();
    assert_eq!(Ok(manifest.clone()), manifest.validated());
}

#[test]
fn a_manifest_from_a_future_schema_version_is_malformed() {
    let manifest = ManifestWire {
        schema_version: 2,
        ..sample_manifest()
    };
    assert_eq!(Err(MalformedTmuxManifestError), manifest.validated());
}

#[test]
fn a_manifest_with_a_malformed_backend_identity_is_malformed() {
    let manifest = ManifestWire {
        backend_identity: "not-a-backend-identity".to_owned(),
        ..sample_manifest()
    };
    assert_eq!(Err(MalformedTmuxManifestError), manifest.validated());
}

#[test]
fn a_shell_identity_wire_round_trips_and_pins_its_exact_json_text() {
    let wire = ShellIdentityWire {
        pid: 4242,
        process_token: "macos:0123456789abcdef0123456789abcdef:1700000000:1".to_owned(),
    };
    let text = serde_json::to_string(&wire).expect("serializable");
    assert_eq!(
        "{\"pid\":4242,\"process_token\":\"macos:0123456789abcdef0123456789abcdef:1700000000:1\"}",
        text
    );
    let round_tripped: ShellIdentityWire = serde_json::from_str(&text).expect("deserializable");
    assert_eq!(wire, round_tripped);
}

#[test]
fn a_shell_identity_validates_the_pid_and_the_process_token() {
    let wire = ShellIdentityWire {
        pid: 4242,
        process_token: "macos:0123456789abcdef0123456789abcdef:1700000000:1".to_owned(),
    };
    let identity = ShellIdentity::try_from(wire).expect("well-formed identity");
    assert_eq!(4242, identity.pid);
}

#[test]
fn a_zero_pid_is_malformed() {
    let wire = ShellIdentityWire {
        pid: 0,
        process_token: "macos:0123456789abcdef0123456789abcdef:1700000000:1".to_owned(),
    };
    assert_eq!(Err(MalformedTmuxShellIdentityError), ShellIdentity::try_from(wire));
}

#[test]
fn a_pid_too_large_for_pid_t_is_malformed() {
    let wire = ShellIdentityWire {
        pid: u32::MAX,
        process_token: "macos:0123456789abcdef0123456789abcdef:1700000000:1".to_owned(),
    };
    assert_eq!(Err(MalformedTmuxShellIdentityError), ShellIdentity::try_from(wire));
}

#[test]
fn an_unparseable_process_token_is_malformed() {
    let wire = ShellIdentityWire {
        pid: 4242,
        process_token: "not-a-process-token".to_owned(),
    };
    assert_eq!(Err(MalformedTmuxShellIdentityError), ShellIdentity::try_from(wire));
}
