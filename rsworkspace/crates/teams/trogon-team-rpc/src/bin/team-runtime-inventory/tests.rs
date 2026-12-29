use std::io;
use std::path::PathBuf;

use anyhow::{Context as _, Result};
use clap::Parser;
use serde_json::json;

use super::*;

fn parse(args: &[&str]) -> Result<Options> {
    Ok(Options::try_parse_from(args)?)
}

fn base_args() -> Vec<&'static str> {
    vec![
        "team-runtime-inventory",
        "--operator-nats-file",
        "/etc/trogon/directory-owner-nats.toml",
    ]
}

/// Fixed lowercase SHA-256 hex fixtures. Digests replace raw arguments.
const OPERATION_DIGEST: &str = "1111111111111111111111111111111111111111111111111111111111111111";
const ARGUMENTS_DIGEST: &str = "2222222222222222222222222222222222222222222222222222222222222222";

fn directory_json() -> serde_json::Value {
    json!({
        "tenant_id": "tenant",
        "project_id": "project",
        "collaboration_ref": "collab",
        "team_id": "team",
    })
}

fn acp_json() -> serde_json::Value {
    json!({
        "tenant_id": "tenant",
        "project_id": "project",
        "broker_account": "broker",
        "agent_revision": 1,
        "agent_id": "agent",
        "namespace": "namespace",
        "session_id": "session",
        "installation_id": "installation",
        "native_session_id": "native",
        "caller_id": "caller",
        "collaboration_ref": "collab",
        "expires_at_ms": 1_700_000_000_000u64,
    })
}

fn operation_json() -> serde_json::Value {
    json!({
        "broker_account": "broker",
        "tenant_id": "tenant",
        "project_id": "project",
        "team_id": "team",
        "agent_id": "agent",
        "agent_revision": 1,
        "managed_session_id": "managed",
        "native_session_id": "native",
        "installation_id": "installation",
        "caller_id": "caller",
        "peer_id": "peer",
        "connector_id": "connector",
        "generation": 1,
        "handoff_id": "handoff",
        "attachment_id": "attachment",
        "reserved_turn": 1,
        "tool_call_id": "tool-call",
        "operation_name": "shell",
        "operation_digest": OPERATION_DIGEST,
        "arguments_digest": ARGUMENTS_DIGEST,
        "expires_at_ms": 4_102_444_800_000_u64,
    })
}

fn grant_issue_json(operation_id: &str) -> serde_json::Value {
    json!({
        "operation_id": operation_id,
        "person_id": "person",
        "expires_at": 4_102_444_800_000_u64,
    })
}

#[test]
fn parses_directory_and_acp_with_required_operator_identity() -> Result<()> {
    let mut args = base_args();
    args.extend(["directory", "register"]);
    let options = parse(&args)?;
    assert_eq!(
        options,
        Options {
            operator_nats_file: PathBuf::from("/etc/trogon/directory-owner-nats.toml"),
            command: Command::Directory {
                action: DirectoryAction::Register,
            },
        }
    );

    let mut args = base_args();
    args[2] = "/etc/trogon/acp-provisioner-nats.toml";
    args.extend(["acp", "provision"]);
    let options = parse(&args)?;
    assert_eq!(
        options.command,
        Command::Acp {
            action: AcpAction::Provision,
        }
    );
    Ok(())
}

#[test]
fn parses_operations_and_grants_with_required_operator_identity() -> Result<()> {
    let mut args = base_args();
    args[2] = "/etc/trogon/execution-owner-nats.toml";
    args.extend(["operations", "provision"]);
    let options = parse(&args)?;
    assert_eq!(
        options.command,
        Command::Operations {
            action: OperationsAction::Provision,
        }
    );

    let mut args = base_args();
    args[2] = "/etc/trogon/policy-owner-nats.toml";
    args.extend(["grants", "issue"]);
    let options = parse(&args)?;
    assert_eq!(
        options.command,
        Command::Grants {
            action: GrantsAction::Issue,
        }
    );

    let mut args = base_args();
    args[2] = "/etc/trogon/policy-owner-nats.toml";
    args.extend(["grants", "revoke"]);
    let options = parse(&args)?;
    assert_eq!(
        options.command,
        Command::Grants {
            action: GrantsAction::Revoke,
        }
    );
    Ok(())
}

#[test]
fn revoke_requires_nonzero_expected_revision() -> Result<()> {
    let mut args = base_args();
    args.extend(["directory", "revoke", "--expected-revision", "3"]);
    let options = parse(&args)?;
    assert_eq!(
        options.command,
        Command::Directory {
            action: DirectoryAction::Revoke { expected_revision: 3 },
        }
    );

    let mut args = base_args();
    args.extend(["acp", "revoke", "--expected-revision", "7"]);
    let options = parse(&args)?;
    assert_eq!(
        options.command,
        Command::Acp {
            action: AcpAction::Revoke { expected_revision: 7 },
        }
    );

    let mut args = base_args();
    args.extend(["operations", "revoke", "--expected-revision", "11"]);
    let options = parse(&args)?;
    assert_eq!(
        options.command,
        Command::Operations {
            action: OperationsAction::Revoke { expected_revision: 11 },
        }
    );

    for invalid in [
        &["directory", "revoke"][..],
        &["directory", "revoke", "--expected-revision", "0"],
        &["acp", "revoke"],
        &["acp", "revoke", "--expected-revision", "0"],
        &["operations", "revoke"],
        &["operations", "revoke", "--expected-revision", "0"],
    ] {
        let mut args = base_args();
        args.extend(invalid);
        assert!(parse(&args).is_err(), "{invalid:?}");
    }
    Ok(())
}

#[test]
fn missing_operator_nats_file_is_required() -> Result<()> {
    let error = Options::try_parse_from(["team-runtime-inventory", "directory", "register"])
        .err()
        .context("operator NATS file is required")?;
    assert_eq!(error.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    Ok(())
}

#[test]
fn directory_facts_require_exact_named_fields() -> Result<()> {
    let facts = parse_directory_facts(directory_json().to_string().as_bytes())?;
    assert_eq!(
        facts,
        DirectoryFacts {
            tenant_id: "tenant".into(),
            project_id: "project".into(),
            collaboration_ref: "collab".into(),
            team_id: "team".into(),
        }
    );

    let mut unknown = directory_json();
    unknown
        .as_object_mut()
        .context("object")?
        .insert("extra".into(), json!("nope"));
    assert!(matches!(
        parse_directory_facts(unknown.to_string().as_bytes()),
        Err(InventoryError::InvalidInput)
    ));

    for invalid in ["", "*", "ten>ant", " leading", "trailing "] {
        let mut bad = directory_json();
        bad.as_object_mut()
            .context("object")?
            .insert("tenant_id".into(), json!(invalid));
        assert!(
            matches!(
                parse_directory_facts(bad.to_string().as_bytes()),
                Err(InventoryError::InvalidInput)
            ),
            "{invalid:?}"
        );
    }
    Ok(())
}

#[test]
fn acp_facts_require_exact_named_fields_and_nonzero_expiry() -> Result<()> {
    let session = parse_acp_facts(acp_json().to_string().as_bytes())?;
    assert_eq!(session.tenant_id, "tenant");
    assert_eq!(session.caller_id, "caller");
    assert_eq!(session.expires_at_ms, 1_700_000_000_000);

    let mut zero = acp_json();
    zero.as_object_mut()
        .context("object")?
        .insert("expires_at_ms".into(), json!(0));
    assert!(matches!(
        parse_acp_facts(zero.to_string().as_bytes()),
        Err(InventoryError::InvalidInput)
    ));

    let mut unknown = acp_json();
    unknown
        .as_object_mut()
        .context("object")?
        .insert("ready".into(), json!(true));
    assert!(matches!(
        parse_acp_facts(unknown.to_string().as_bytes()),
        Err(InventoryError::InvalidInput)
    ));
    Ok(())
}

#[test]
fn operation_facts_require_exact_named_fields_and_digests() -> Result<()> {
    let operation = parse_operation_facts(operation_json().to_string().as_bytes())?;
    assert_eq!(operation.tenant_id, "tenant");
    assert_eq!(operation.operation_name, "shell");
    assert_eq!(operation.operation_id()?.len(), 64);

    let mut unknown = operation_json();
    unknown
        .as_object_mut()
        .context("object")?
        .insert("prompt".into(), json!("untrusted display text"));
    assert!(matches!(
        parse_operation_facts(unknown.to_string().as_bytes()),
        Err(InventoryError::InvalidInput)
    ));

    let mut bad_digest = operation_json();
    bad_digest
        .as_object_mut()
        .context("object")?
        .insert("arguments_digest".into(), json!("not-a-digest"));
    assert!(matches!(
        parse_operation_facts(bad_digest.to_string().as_bytes()),
        Err(InventoryError::InvalidInput)
    ));
    Ok(())
}

#[test]
fn grant_issue_facts_require_live_operation_id_and_person() -> Result<()> {
    let operation_id = parse_operation_facts(operation_json().to_string().as_bytes())?.operation_id()?;
    let facts = parse_grant_issue_facts(grant_issue_json(&operation_id).to_string().as_bytes())?;
    assert_eq!(facts.operation_id, operation_id);
    assert_eq!(facts.person_id, "person");

    let mut wildcard = grant_issue_json(&operation_id);
    wildcard
        .as_object_mut()
        .context("object")?
        .insert("person_id".into(), json!("*"));
    assert!(matches!(
        parse_grant_issue_facts(wildcard.to_string().as_bytes()),
        Err(InventoryError::InvalidInput)
    ));

    let mut scope = grant_issue_json(&operation_id);
    scope
        .as_object_mut()
        .context("object")?
        .insert("arguments".into(), json!({"cmd":"id"}));
    assert!(matches!(
        parse_grant_issue_facts(scope.to_string().as_bytes()),
        Err(InventoryError::InvalidInput)
    ));

    assert!(matches!(
        parse_grant_issue_facts(grant_issue_json("ABC").to_string().as_bytes()),
        Err(InventoryError::InvalidInput)
    ));
    Ok(())
}

#[test]
fn rejects_duplicate_keys_trailing_documents_and_oversized_stdin() -> Result<()> {
    let mut input = directory_json().to_string().into_bytes();
    assert!(read_facts(input.as_slice()).is_ok());

    let duplicate = br#"{"tenant_id":"tenant","tenant_id":"other","project_id":"project","collaboration_ref":"collab","team_id":"team"}"#;
    assert!(matches!(
        parse_directory_facts(&duplicate[..]),
        Err(InventoryError::InvalidInput)
    ));

    let mut doubled = input.clone();
    doubled.extend_from_slice(&input);
    assert!(matches!(
        parse_directory_facts(doubled.as_slice()),
        Err(InventoryError::InvalidInput)
    ));

    input.resize(MAX_FACTS_BYTES as usize, b' ');
    assert!(read_facts(input.as_slice()).is_ok());
    input.extend_from_slice(b" ");
    let mut cursor = io::Cursor::new(input);
    assert!(matches!(read_facts(&mut cursor), Err(InventoryError::InvalidInput)));
    assert_eq!(cursor.position(), MAX_FACTS_BYTES + 1);
    Ok(())
}

#[test]
fn rejects_positional_arrays_for_owner_facts() {
    assert!(matches!(
        read_facts(&br#"["tenant","project","collab","team"]"#[..]),
        Err(InventoryError::InvalidInput)
    ));
    assert!(matches!(
        read_facts(&br#"["tenant"]"#[..]),
        Err(InventoryError::InvalidInput)
    ));
}

#[test]
fn writes_operation_and_grant_receipts_without_secrets() -> Result<()> {
    let mut out = Vec::new();
    write_outcome(
        &mut out,
        Outcome::Operation {
            status: "provisioned",
            revision: 3,
            operation_id: "a".repeat(64),
        },
    )?;
    let text = String::from_utf8(out)?;
    assert!(text.contains("\"status\":\"provisioned\""));
    assert!(text.contains("\"revision\":3"));
    assert!(text.contains(&format!("\"operation_id\":\"{}\"", "a".repeat(64))));
    assert!(!text.contains("arguments"));
    assert!(!text.contains("prompt"));
    Ok(())
}

mod tls_tests;
