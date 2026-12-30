use clap::Parser;
use nkeys::KeyPair;
use serde_json::json;

use super::*;
use crate::cli::{Cli, Command};

fn command(role: &str, identity: &[&str], action: &[&str]) -> Result<Args, clap::Error> {
    let args = [
        "trogon-provider-gateway",
        "session-approval",
        "--tenant",
        "account",
        "--role",
        role,
        "--nats-url",
        "tls://localhost:4222",
    ];
    let cli = Cli::try_parse_from(args.into_iter().chain(identity.iter().chain(action).copied()))?;
    let Some(Command::SessionApproval(options)) = cli.command else {
        panic!("expected Session approval")
    };
    Ok(options)
}

#[test]
fn session_approval_requires_exactly_one_publisher_identity() {
    let action = ["approve", "--expires-at-ms", "1"];
    let creds = ["--creds", "/operator.creds"];
    let pair = ["--client-cert", "/cert.pem", "--client-key", "/key.pem"];
    for role in ["launch", "primary", "turn", "source", "scheduler", "exit-observer"] {
        let args = command(role, &creds, &action).unwrap();
        assert_eq!(ApprovalRole::from(args.role).as_str(), role);
        assert!(command(role, &pair, &action).is_ok());
    }
    for invalid in ["reader", "stream", "unknown"] {
        assert!(command(invalid, &creds, &action).is_err());
    }
    for invalid in [
        &[][..],
        &pair[..2],
        &pair[2..],
        &[creds.as_slice(), pair.as_slice()].concat(),
    ] {
        assert!(command("source", invalid, &action).is_err());
    }
}

#[test]
fn session_approval_requires_explicit_action_with_positive_revision_or_deadline() {
    let creds = ["--creds", "/operator.creds"];
    let args = command("primary", &creds, &["revoke", "--revision", "3"]).unwrap();
    assert!(matches!(args.action, Action::Revoke { revision: 3 }));
    for invalid in [
        &[][..],
        &["approve"],
        &["revoke"],
        &["approve", "--expires-at-ms", "0"],
        &["revoke", "--revision", "0"],
        &["revoke", "--expires-at-ms", "1"],
        &["approve", "--revision", "1"],
    ] {
        assert!(command("primary", &creds, invalid).is_err());
    }
}

#[test]
fn session_approval_rejects_trailing_documents_and_limits_reads() {
    let tenant = TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap();
    let mut input = json!({
        "tenant": tenant.as_str(), "namespace": "workspace", "session_id":"session",
        "decision":{"source":{"grant_id":"grant", "caller":{"kind":"person","id":"reader"}, "plan_digest":"ab".repeat(32)}}
    }).to_string().into_bytes();
    let role = ApprovalRole::Source;
    assert!(matches!(
        read_decision(input.as_slice(), &tenant, role),
        Ok(Decision::Source(_))
    ));
    assert!(matches!(
        read_decision([input.as_slice(), input.as_slice()].concat().as_slice(), &tenant, role),
        Err(SessionApprovalError::InvalidInput)
    ));
    input.resize(MAX_DECISION_BYTES as usize, b' ');
    assert!(read_decision(input.as_slice(), &tenant, role).is_ok());
    input.extend_from_slice(b"     ");
    let mut cursor = io::Cursor::new(input);
    assert!(matches!(
        read_decision(&mut cursor, &tenant, role),
        Err(SessionApprovalError::InvalidInput)
    ));
    assert_eq!(cursor.position(), MAX_DECISION_BYTES + 1);
}

#[test]
fn reader_checks_have_no_publisher_options() {
    let mut args = [
        "trogon-provider-gateway",
        "session-worker-check",
        "--tenant",
        "account",
        "--nats-url",
        "tls://localhost:4222",
        "--creds",
        "/reader.creds",
    ];
    assert!(matches!(
        Cli::try_parse_from(args).unwrap().command,
        Some(Command::SessionWorkerCheck(_))
    ));
    args[1] = "session-assignment-check";
    assert!(matches!(
        Cli::try_parse_from(args).unwrap().command,
        Some(Command::SessionAssignmentCheck(_))
    ));
    args[1] = "session-handoff-check";
    assert!(matches!(
        Cli::try_parse_from(args).unwrap().command,
        Some(Command::SessionHandoffCheck(_))
    ));
    for extra in [
        ["--role", "launch"],
        ["--role", "reader"],
        ["revoke", "--revision"],
        ["approve", "--expires-at-ms"],
    ] {
        for command in [
            "session-worker-check",
            "session-assignment-check",
            "session-handoff-check",
        ] {
            args[1] = command;
            assert!(Cli::try_parse_from(args.into_iter().chain(extra)).is_err());
        }
    }
}
