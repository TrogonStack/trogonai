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

    for invalid in [
        &["directory", "revoke"][..],
        &["directory", "revoke", "--expected-revision", "0"],
        &["acp", "revoke"],
        &["acp", "revoke", "--expected-revision", "0"],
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

mod tls_tests;
