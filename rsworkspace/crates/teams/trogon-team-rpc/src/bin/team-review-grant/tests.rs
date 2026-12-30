use std::io;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context as _, Result};
use clap::Parser;
use serde_json::json;

use super::*;

fn parse(args: &[&str]) -> Result<Options> {
    Ok(Options::try_parse_from(args)?)
}

fn base_args() -> Vec<&'static str> {
    vec![
        "team-review-grant",
        "--operator-nats-file",
        "/etc/trogon/review-grant-nats.toml",
        "--tenant",
        "demo",
    ]
}

fn now_ms() -> Result<u64> {
    Ok(u64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

fn issue_json(expires_at: u64) -> serde_json::Value {
    json!({
        "project_id": "shop",
        "team_id": "checkout",
        "agent_id": "sol",
        "person_id": "quinn",
        "expires_at": expires_at,
    })
}

fn sample_receipt(expires_at: u64) -> serde_json::Value {
    json!({
        "revision": 1,
        "bucket_created": "2026-01-01T00:00:00Z",
        "expected": {
            "version": 1,
            "tenant_id": "demo",
            "project_id": "shop",
            "team_id": "checkout",
            "agent_id": "sol",
            "person_id": "quinn",
            "purpose": "review_focus",
            "expires_at": expires_at,
        }
    })
}

#[test]
fn parses_required_operator_identity_tenant_and_subcommands() -> Result<()> {
    for (verb, command) in [
        ("issue", Command::Issue),
        ("check", Command::Check),
        ("replace", Command::Replace),
        ("revoke", Command::Revoke),
    ] {
        let mut args = base_args();
        args.push(verb);
        assert_eq!(
            parse(&args)?,
            Options {
                operator_nats_file: PathBuf::from("/etc/trogon/review-grant-nats.toml"),
                tenant: "demo".into(),
                command,
            }
        );
    }
    Ok(())
}

#[test]
fn missing_operator_nats_file_and_tenant_are_required() -> Result<()> {
    let error = Options::try_parse_from(["team-review-grant", "--tenant", "demo", "issue"])
        .err()
        .context("operator NATS file is required")?;
    assert_eq!(error.kind(), clap::error::ErrorKind::MissingRequiredArgument);

    let error = Options::try_parse_from([
        "team-review-grant",
        "--operator-nats-file",
        "/etc/trogon/review-grant-nats.toml",
        "issue",
    ])
    .err()
    .context("tenant is required")?;
    assert_eq!(error.kind(), clap::error::ErrorKind::MissingRequiredArgument);
    Ok(())
}

#[test]
fn issue_facts_require_exact_named_fields_and_nonzero_expiry() -> Result<()> {
    let expires_at = now_ms()? + 60_000;
    let grant = parse_issue("demo", issue_json(expires_at).to_string().as_bytes())?;
    assert_eq!(grant.tenant_id, "demo");
    assert_eq!(grant.project_id, "shop");
    assert_eq!(grant.team_id, "checkout");
    assert_eq!(grant.agent_id, "sol");
    assert_eq!(grant.person_id, "quinn");
    assert_eq!(grant.expires_at, expires_at);

    let mut zero = issue_json(expires_at);
    zero.as_object_mut()
        .context("object")?
        .insert("expires_at".into(), json!(0));
    assert!(matches!(
        parse_issue("demo", zero.to_string().as_bytes()),
        Err(GrantError::InvalidInput)
    ));

    let mut unknown = issue_json(expires_at);
    unknown
        .as_object_mut()
        .context("object")?
        .insert("tenant_id".into(), json!("demo"));
    assert!(matches!(
        parse_issue("demo", unknown.to_string().as_bytes()),
        Err(GrantError::InvalidInput)
    ));

    for invalid in ["", "*", "ten>ant", " leading", "trailing "] {
        let mut bad = issue_json(expires_at);
        bad.as_object_mut()
            .context("object")?
            .insert("project_id".into(), json!(invalid));
        assert!(
            matches!(
                parse_issue("demo", bad.to_string().as_bytes()),
                Err(GrantError::InvalidInput)
            ),
            "{invalid:?}"
        );
    }
    Ok(())
}

#[test]
fn replace_and_revoke_require_receipt_tenant_match_before_io() -> Result<()> {
    let expires_at = now_ms()? + 60_000;
    let mut foreign = sample_receipt(expires_at);
    foreign["expected"]["tenant_id"] = json!("other");
    let replace = json!({
        "receipt": foreign,
        "expires_at": expires_at + 1,
    });
    assert!(matches!(
        prepare("demo", Command::Replace, replace.to_string().as_bytes()),
        Err(GrantError::Denied)
    ));

    let revoke = json!({ "receipt": sample_receipt(expires_at) });
    assert!(matches!(
        prepare("other", Command::Revoke, revoke.to_string().as_bytes()),
        Err(GrantError::Denied)
    ));

    let matched = prepare(
        "demo",
        Command::Replace,
        json!({
            "receipt": sample_receipt(expires_at),
            "expires_at": expires_at + 1,
        })
        .to_string()
        .as_bytes(),
    )?;
    assert!(matches!(matched, Prepared::Replace { .. }));
    Ok(())
}

#[test]
fn rejects_trailing_documents_arrays_and_oversized_stdin() -> Result<()> {
    let expires_at = now_ms()? + 60_000;
    let mut input = issue_json(expires_at).to_string().into_bytes();
    assert!(read_facts(input.as_slice()).is_ok());

    let mut doubled = input.clone();
    doubled.extend_from_slice(&input);
    assert!(matches!(
        parse_issue("demo", doubled.as_slice()),
        Err(GrantError::InvalidInput)
    ));

    assert!(matches!(
        read_facts(&br#"["shop","checkout","sol","quinn"]"#[..]),
        Err(GrantError::InvalidInput)
    ));

    input.resize(MAX_FACTS_BYTES as usize, b' ');
    assert!(read_facts(input.as_slice()).is_ok());
    input.extend_from_slice(b" ");
    let mut cursor = io::Cursor::new(input);
    assert!(matches!(read_facts(&mut cursor), Err(GrantError::InvalidInput)));
    assert_eq!(cursor.position(), MAX_FACTS_BYTES + 1);
    Ok(())
}

#[test]
fn errors_and_debug_never_echo_receipts_or_secrets() -> Result<()> {
    for error in [
        GrantError::InvalidInput,
        GrantError::Identity,
        GrantError::Connection,
        GrantError::Open,
        GrantError::Denied,
        GrantError::NotFound,
        GrantError::Conflict,
        GrantError::Unavailable,
        GrantError::Receipt,
        GrantError::CheckUnavailable,
    ] {
        let mut output = Vec::new();
        write_failure(&mut output, &error)?;
        let display = String::from_utf8(output)?;
        if matches!(error, GrantError::Conflict | GrantError::Unavailable) {
            assert!(display.contains("do not retry"));
        }
        let debug = format!("{error:?}");
        for leak in [
            "quinn",
            "bucket_created",
            "creds",
            "password",
            "tls://",
            "\"revision\"",
            "review_focus",
            "/etc/trogon",
        ] {
            assert!(!display.contains(leak));
            assert!(!debug.contains(leak));
        }
        assert!(!debug.contains(' '), "{debug}");
    }
    Ok(())
}

#[test]
fn refuses_wildcard_and_empty_tenant_tokens() {
    assert!(!exact_id("*"));
    assert!(!exact_id(">"));
    assert!(!exact_id(""));
    assert!(!exact_id("ten*ant"));
    assert!(exact_id("demo"));
}

#[test]
fn maps_service_errors_without_retries_or_payload() {
    assert!(matches!(
        GrantError::from(TeamServiceError::Conflict),
        GrantError::Conflict
    ));
    assert!(matches!(
        GrantError::from(TeamServiceError::NotFound),
        GrantError::NotFound
    ));
    assert!(matches!(
        GrantError::from(TeamServiceError::Unavailable),
        GrantError::Unavailable
    ));
    assert!(matches!(
        map_check(TeamServiceError::Unavailable),
        GrantError::CheckUnavailable
    ));
    assert!(matches!(map_check(TeamServiceError::NotFound), GrantError::NotFound));
}

#[test]
fn revoke_writes_fixed_success_without_receipt_body() -> Result<()> {
    let mut output = Vec::new();
    write_revoked(&mut output)?;
    assert_eq!(output, b"{\"status\":\"revoked\"}\n");
    Ok(())
}

#[test]
fn expired_facts_only_qualify_for_reconciliation() {
    let input = issue_json(1).to_string();
    assert!(matches!(
        prepare("demo", Command::Issue, input.as_bytes()),
        Err(GrantError::InvalidInput)
    ));
    assert!(matches!(
        prepare("demo", Command::Check, input.as_bytes()),
        Ok(Prepared::Check(_))
    ));
}

mod tls_tests;
