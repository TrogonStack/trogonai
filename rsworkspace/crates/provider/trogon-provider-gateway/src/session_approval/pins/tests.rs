mod assignment_tests;
mod handoff_tests;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::SigningKey;
use ed25519_dalek::VerifyingKey;
use nkeys::KeyPair;
use rand_core::OsRng;
use serde_json::json;
use trogon_model_access::provider_connection::validation::session::ApprovalRole;
use trogon_secrets_client::TenantAccount;

use super::super::SessionApprovalError;
use super::Decision;
use super::parse;

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn hex32(byte: u8) -> String {
    hex::encode([byte; 32])
}

fn key_hex(key: &VerifyingKey) -> String {
    hex::encode(key.as_bytes())
}

fn pair() -> (VerifyingKey, VerifyingKey) {
    (
        SigningKey::generate(&mut OsRng).verifying_key(),
        SigningKey::generate(&mut OsRng).verifying_key(),
    )
}

fn principal() -> serde_json::Value {
    json!({"kind": "person", "id": "fixture"})
}

fn service_principal() -> serde_json::Value {
    json!({"kind": "service", "id": "writer"})
}

fn driver() -> serde_json::Value {
    json!({
        "driver_id": "responses",
        "version": "1",
        "definition_digest": hex32(0x11),
        "translation_contract": {
            "message_type": "fixture.Translation",
            "version": "1",
            "definition_digest": hex32(0x12)
        }
    })
}

fn envelope(tenant: &TenantAccount, decision: serde_json::Value) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "tenant": tenant.as_str(),
        "namespace": "workspace",
        "session_id": "session",
        "decision": decision
    }))
    .unwrap()
}

fn launch_decision(supervisor: &VerifyingKey, confirmation: &VerifyingKey) -> serde_json::Value {
    json!({
        "launch": {
            "attempt": "attempt-1",
            "execution_subject": "supervisor",
            "start_digest": hex32(1),
            "host_artifact_digest": hex32(2),
            "supervisor_artifact_digest": hex32(3),
            "product_artifact_digest": hex32(4),
            "adapter_artifact_digest": hex32(5),
            "supervisor_key": key_hex(supervisor),
            "confirmation_key": key_hex(confirmation)
        }
    })
}

#[test]
fn launch_pins_decode_for_the_launch_role() {
    let tenant = tenant();
    let (supervisor, confirmation) = pair();
    let Decision::Launch(pins) = parse(
        &envelope(&tenant, launch_decision(&supervisor, &confirmation)),
        &tenant,
        ApprovalRole::Launch,
    )
    .unwrap() else {
        panic!("expected launch");
    };
    assert_eq!(pins.tenant.as_str(), tenant.as_str());
    assert_eq!(pins.key.session_id(), "session");
    assert_eq!(pins.key.namespace().as_str(), "workspace");
    assert_eq!(pins.attempt, "attempt-1");
    assert_eq!(pins.execution_subject, "supervisor");
    assert_eq!(pins.start_digest, [1; 32]);
    assert_eq!(pins.supervisor_key, supervisor);
    assert_eq!(pins.confirmation_key, confirmation);
}

#[test]
fn primary_source_and_turn_pins_decode_for_their_roles() {
    let tenant = tenant();
    let Decision::Primary(primary) = parse(
        &envelope(
            &tenant,
            json!({
                "primary": {
                    "attempt": "attempt-1",
                    "reader": principal(),
                    "audience": "model-access",
                    "plan_digest": hex32(9),
                    "model": "gpt-test",
                    "driver": driver()
                }
            }),
        ),
        &tenant,
        ApprovalRole::Primary,
    )
    .unwrap() else {
        panic!("expected primary");
    };
    assert_eq!(primary.attempt, "attempt-1");
    assert_eq!(primary.model, "gpt-test");
    assert_eq!(primary.plan_digest, [9; 32]);
    assert_eq!(primary.audience.as_str(), "model-access");

    let Decision::Source(source) = parse(
        &envelope(
            &tenant,
            json!({
                "source": {
                    "grant_id": "grant-1",
                    "caller": principal(),
                    "plan_digest": hex32(7)
                }
            }),
        ),
        &tenant,
        ApprovalRole::Source,
    )
    .unwrap() else {
        panic!("expected source");
    };
    assert_eq!(source.grant_id.as_str(), "grant-1");
    assert_eq!(source.plan_digest, [7; 32]);

    let Decision::Turn(turn) = parse(
        &envelope(
            &tenant,
            json!({
                "turn": {
                    "caller": principal(),
                    "outcome_writer": service_principal(),
                    "plan_digest": hex32(8),
                    "execution_attempt_id": "attempt-1",
                    "started_digest": hex32(9),
                    "turn_id": "turn-one",
                    "user_message_id": "user-one",
                    "assistant_message_id": "assistant-one",
                    "prompt_text_digest": hex32(10)
                }
            }),
        ),
        &tenant,
        ApprovalRole::Turn,
    )
    .unwrap() else {
        panic!("expected turn");
    };
    assert_eq!(turn.pins.turn_id(), "turn-one");
    assert_eq!(turn.pins.execution_attempt_id(), "attempt-1");
    assert_eq!(turn.pins.prompt_text_digest(), &[10; 32]);
}

#[test]
fn start_end_and_recovered_exit_pins_decode_command_bytes() {
    let tenant = tenant();
    let original = STANDARD.encode(b"exact-command-bytes");
    let Decision::Start(start) = parse(
        &envelope(
            &tenant,
            json!({
                "start": {
                    "attempt": "attempt-1",
                    "caller": principal(),
                    "original_base64": original
                }
            }),
        ),
        &tenant,
        ApprovalRole::Scheduler,
    )
    .unwrap() else {
        panic!("expected start");
    };
    assert_eq!(start.original, b"exact-command-bytes");

    let Decision::End(end) = parse(
        &envelope(
            &tenant,
            json!({
                "end": {
                    "attempt": "attempt-1",
                    "caller": principal(),
                    "original_base64": original
                }
            }),
        ),
        &tenant,
        ApprovalRole::ExitObserver,
    )
    .unwrap() else {
        panic!("expected end");
    };
    assert_eq!(end.original, b"exact-command-bytes");

    let Decision::RecoveredExit(recovered) = parse(
        &envelope(
            &tenant,
            json!({
                "recovered_exit": {
                    "attempt": "attempt-1",
                    "caller": principal(),
                    "original_base64": original,
                    "start_digest": hex32(3)
                }
            }),
        ),
        &tenant,
        ApprovalRole::ExitObserver,
    )
    .unwrap() else {
        panic!("expected recovered_exit");
    };
    assert_eq!(recovered.end.original, b"exact-command-bytes");
    assert_eq!(recovered.start_digest, [3; 32]);
}

#[test]
fn role_tenant_and_readonly_mismatches_are_invalid_input() {
    let other = tenant();
    let tenant = tenant();
    let (supervisor, confirmation) = pair();
    let body = envelope(&tenant, launch_decision(&supervisor, &confirmation));
    assert!(matches!(
        parse(&body, &tenant, ApprovalRole::Primary),
        Err(SessionApprovalError::InvalidInput)
    ));
    assert!(matches!(
        parse(&body, &other, ApprovalRole::Launch),
        Err(SessionApprovalError::InvalidInput)
    ));
    assert!(matches!(
        parse(&body, &tenant, ApprovalRole::ReadOnly),
        Err(SessionApprovalError::InvalidInput)
    ));
}

#[test]
fn malformed_hex_keys_duplicates_and_wildcards_are_invalid_input() {
    let tenant = tenant();
    let (supervisor, confirmation) = pair();
    let mut launch = launch_decision(&supervisor, &confirmation);
    launch["launch"]["start_digest"] = json!(hex32(0xab).to_ascii_uppercase());
    assert!(matches!(
        parse(&envelope(&tenant, launch), &tenant, ApprovalRole::Launch),
        Err(SessionApprovalError::InvalidInput)
    ));

    let mut equal = launch_decision(&supervisor, &supervisor);
    assert!(matches!(
        parse(&envelope(&tenant, equal.clone()), &tenant, ApprovalRole::Launch),
        Err(SessionApprovalError::InvalidInput)
    ));

    let mut identity = [0u8; 32];
    identity[0] = 1;
    let weak = VerifyingKey::from_bytes(&identity).unwrap();
    equal = launch_decision(&weak, &confirmation);
    assert!(matches!(
        parse(&envelope(&tenant, equal), &tenant, ApprovalRole::Launch),
        Err(SessionApprovalError::InvalidInput)
    ));

    let valid = String::from_utf8(envelope(&tenant, launch_decision(&supervisor, &confirmation))).unwrap();
    let duplicate = valid.replacen(
        r#""session_id":"session""#,
        r#""session_id":"session","session_id":"other""#,
        1,
    );
    assert!(matches!(
        parse(duplicate.as_bytes(), &tenant, ApprovalRole::Launch),
        Err(SessionApprovalError::InvalidInput)
    ));

    let wildcard = envelope(
        &tenant,
        json!({
            "source": {
                "grant_id": "grant*",
                "caller": principal(),
                "plan_digest": hex32(7)
            }
        }),
    );
    assert!(matches!(
        parse(&wildcard, &tenant, ApprovalRole::Source),
        Err(SessionApprovalError::InvalidInput)
    ));

    let whitespace = envelope(
        &tenant,
        json!({
            "primary": {
                "attempt": " ",
                "reader": principal(),
                "audience": "model-access",
                "plan_digest": hex32(9),
                "model": "gpt-test",
                "driver": driver()
            }
        }),
    );
    assert!(matches!(
        parse(&whitespace, &tenant, ApprovalRole::Primary),
        Err(SessionApprovalError::InvalidInput)
    ));

    let unknown = envelope(
        &tenant,
        json!({
            "launch": {
                "attempt": "attempt-1",
                "execution_subject": "supervisor",
                "start_digest": hex32(1),
                "host_artifact_digest": hex32(2),
                "supervisor_artifact_digest": hex32(3),
                "product_artifact_digest": hex32(4),
                "adapter_artifact_digest": hex32(5),
                "supervisor_key": key_hex(&supervisor),
                "confirmation_key": key_hex(&confirmation),
                "extra": true
            }
        }),
    );
    assert!(matches!(
        parse(&unknown, &tenant, ApprovalRole::Launch),
        Err(SessionApprovalError::InvalidInput)
    ));
}

#[test]
fn principal_requires_unique_named_fields() {
    let tenant = tenant();
    let source = json!({"source":{"grant_id":"grant","caller":principal(),"plan_digest":hex32(7)}});
    let valid = String::from_utf8(envelope(&tenant, source)).unwrap();
    parse(valid.as_bytes(), &tenant, ApprovalRole::Source).unwrap();
    for invalid in [
        valid.replace(&principal().to_string(), r#"["person","fixture"]"#),
        valid.replace(r#""id":"fixture""#, r#""id":"fixture","\u0069d":"other""#),
    ] {
        assert!(matches!(
            parse(invalid.as_bytes(), &tenant, ApprovalRole::Source),
            Err(SessionApprovalError::InvalidInput)
        ));
    }
}

#[test]
fn command_bytes_respect_the_session_wire_limit() {
    let limit = trogon_session_store::MAX_SESSION_FACT_PLAINTEXT_BYTES;
    assert!(super::original_bytes(&STANDARD.encode(vec![1; limit])).is_ok());
    assert!(matches!(
        super::original_bytes(&STANDARD.encode(vec![1; limit + 1])),
        Err(SessionApprovalError::InvalidInput)
    ));
}

fn worker_input(account: &TenantAccount) -> serde_json::Value {
    let (supervisor, confirmation) = pair();
    json!({
        "tenant": account.as_str(), "namespace": "workspace", "session_id": "session",
        "launch": launch_decision(&supervisor, &confirmation)["launch"],
        "primary": {
            "attempt": "attempt-1", "reader": principal(), "audience": "model-access",
            "plan_digest": hex32(9), "model": "gpt-test", "driver": driver()
        }
    })
}

#[test]
fn worker_check_requires_one_exact_attempt_and_tenant() {
    let other = tenant();
    let account = tenant();
    let mut input = worker_input(&account);
    let parse = |record: &serde_json::Value, tenant: &TenantAccount| {
        super::parse_worker(&serde_json::to_vec(record).unwrap(), tenant)
    };
    let (launch, primary) = parse(&input, &account).unwrap();
    assert_eq!(launch.key, primary.key);
    assert_eq!(launch.attempt, primary.attempt);
    assert!(parse(&input, &other).is_err());
    input["primary"]["attempt"] = json!("attempt-2");
    assert!(parse(&input, &account).is_err());
    input["primary"]["attempt"] = json!("attempt-1");
    input["role"] = json!("launch");
    assert!(parse(&input, &account).is_err());
}
