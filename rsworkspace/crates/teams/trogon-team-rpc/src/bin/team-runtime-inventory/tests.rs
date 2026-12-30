use std::io;
use std::path::PathBuf;

use anyhow::{Context as _, Result};
use async_nats::jetstream::kv;
use clap::Parser;
use serde_json::json;
use trogon_nats::test_support::JetStreamTestServer;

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

fn live_acp_json() -> serde_json::Value {
    let mut session = acp_json();
    session["expires_at_ms"] = json!(4_102_444_800_000_u64);
    session
}

fn directory_check(expected_revision: u64) -> Command {
    Command::Directory {
        action: DirectoryAction::Check { expected_revision },
    }
}

fn acp_check(expected_revision: u64) -> Command {
    Command::Acp {
        action: AcpAction::Check { expected_revision },
    }
}

async fn stream_head(bucket: &kv::Store) -> Result<u64> {
    Ok(bucket.stream.get_info().await?.state.last_sequence)
}

async fn open_safe_buckets() -> Result<(
    JetStreamTestServer,
    async_nats::jetstream::Context,
    kv::Store,
    kv::Store,
)> {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let js = broker.jetstream().await;
    let directory = js
        .create_key_value(kv::Config {
            bucket: "TEAM_DIRECTORY".into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let acp = js
        .create_key_value(kv::Config {
            bucket: "TEAM_ACP_SESSIONS".into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    Ok((broker, js, directory, acp))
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
fn check_requires_nonzero_expected_revision() -> Result<()> {
    for (verb, expected) in [("directory", directory_check(3)), ("acp", acp_check(3))] {
        let mut args = base_args();
        args.extend([verb, "check", "--expected-revision", "3"]);
        assert_eq!(parse(&args)?.command, expected);
    }

    for invalid in [
        &["directory", "check"][..],
        &["directory", "check", "--expected-revision", "0"],
        &["acp", "check"],
        &["acp", "check", "--expected-revision", "0"],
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

#[test]
fn check_receipt_reports_only_the_revision_and_distinguishes_failed_reads() -> Result<()> {
    let (status, revision) = check_receipt(Ok(("private", 7)), &"private", 7)?;
    let mut output = Vec::new();
    write_receipt(&mut output, status, revision)?;
    assert_eq!(output, b"{\"status\":\"matched\",\"revision\":7}\n");
    assert!(matches!(
        check_receipt(Err(TeamServiceError::Unavailable), &"private", 7),
        Err(InventoryError::CheckUnavailable)
    ));
    Ok(())
}

#[tokio::test]
async fn check_denies_exact_but_expired_acp_receipt() -> Result<()> {
    let (_broker, js, _, acp) = open_safe_buckets().await?;
    // Seed an already expired record without racing a wall-clock deadline.
    let key = format!("{}.{}", hex::encode("tenant"), hex::encode("caller"));
    let record = json!({"version": 1, "session": acp_json()});
    let revision = acp.put(&key, serde_json::to_vec(&record)?.into()).await?;
    assert!(matches!(
        dispatch(&js, acp_check(revision), &serde_json::to_vec(&acp_json())?).await,
        Err(InventoryError::Denied)
    ));
    assert_eq!(stream_head(&acp).await?, revision);
    Ok(())
}

#[tokio::test]
async fn check_confirms_exact_live_receipts_without_writes() -> Result<()> {
    let (_broker, js, directory_bucket, acp_bucket) = open_safe_buckets().await?;
    let mapping = serde_json::to_vec(&directory_json())?;
    let session = serde_json::to_vec(&live_acp_json())?;
    let register = Command::Directory {
        action: DirectoryAction::Register,
    };
    let provision = Command::Acp {
        action: AcpAction::Provision,
    };

    assert!(matches!(
        dispatch(&js, directory_check(1), &mapping).await,
        Err(InventoryError::NotFound)
    ));
    assert!(matches!(
        dispatch(&js, acp_check(1), &session).await,
        Err(InventoryError::Denied)
    ));

    let registered = dispatch(&js, register, &mapping).await?;
    let provisioned = dispatch(&js, provision.clone(), &session).await?;
    assert_eq!(registered.0, "registered");
    assert_eq!(provisioned.0, "provisioned");

    let mut wrong_team = directory_json();
    wrong_team["team_id"] = json!("other");
    let wrong_team = serde_json::to_vec(&wrong_team)?;
    let mut wrong_project = live_acp_json();
    wrong_project["project_id"] = json!("elsewhere");
    let wrong_project = serde_json::to_vec(&wrong_project)?;
    let mut other_caller = live_acp_json();
    other_caller["caller_id"] = json!("remy");
    other_caller["agent_id"] = json!("remy");
    other_caller["installation_id"] = json!("installation-remy");
    other_caller["native_session_id"] = json!("native-remy");
    other_caller["session_id"] = json!("provider-remy");
    let other_record = serde_json::to_vec(&other_caller)?;

    let directory_head = stream_head(&directory_bucket).await?;
    let acp_head = stream_head(&acp_bucket).await?;
    assert!(matches!(
        dispatch(&js, directory_check(registered.1), &wrong_team).await,
        Err(InventoryError::Mismatch)
    ));
    assert!(matches!(
        dispatch(&js, directory_check(registered.1 + 1), &mapping).await,
        Err(InventoryError::Mismatch)
    ));
    assert!(matches!(
        dispatch(&js, acp_check(provisioned.1), &wrong_project).await,
        Err(InventoryError::Mismatch)
    ));
    assert!(matches!(
        dispatch(&js, acp_check(provisioned.1 + 1), &session).await,
        Err(InventoryError::Mismatch)
    ));
    assert!(matches!(
        dispatch(&js, acp_check(1), &other_record).await,
        Err(InventoryError::Denied)
    ));
    assert_eq!(
        dispatch(&js, directory_check(registered.1), &mapping).await?,
        ("matched", registered.1)
    );
    assert_eq!(
        dispatch(&js, acp_check(provisioned.1), &session).await?,
        ("matched", provisioned.1)
    );
    assert_eq!(stream_head(&directory_bucket).await?, directory_head);
    assert_eq!(stream_head(&acp_bucket).await?, acp_head);

    let other = dispatch(&js, provision, &other_record).await?;
    assert_eq!(
        dispatch(&js, acp_check(other.1), &other_record).await?,
        ("matched", other.1)
    );
    assert_eq!(
        dispatch(&js, acp_check(provisioned.1), &session).await?,
        ("matched", provisioned.1)
    );
    assert!(matches!(
        dispatch(&js, acp_check(other.1), &session).await,
        Err(InventoryError::Mismatch)
    ));

    assert_eq!(stream_head(&directory_bucket).await?, directory_head);
    assert_eq!(stream_head(&acp_bucket).await?, other.1);
    Ok(())
}

mod tls_tests;
