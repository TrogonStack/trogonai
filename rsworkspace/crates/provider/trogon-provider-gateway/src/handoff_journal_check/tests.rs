//! CLI pin parsing for the handoff journal check.

use clap::Parser;
use nkeys::{KeyPair, XKey};

use super::{Args, HandoffJournalCheckError, pins};
use crate::cli::{Cli, Command};

fn account() -> String {
    KeyPair::new_account().public_key()
}

fn xkey() -> String {
    XKey::new().public_key()
}

fn parse(argv: &[&str]) -> Result<Args, clap::Error> {
    let cli = Cli::try_parse_from(argv)?;
    let Some(Command::HandoffJournalCheck(args)) = cli.command else {
        panic!("expected handoff-journal-check");
    };
    Ok(args)
}

fn args(tenant: &str, sender: &str, recipient: &str, primary: &str, recovery: &str) -> Args {
    parse(&[
        "trogon-provider-gateway",
        "handoff-journal-check",
        "--journals",
        "/run/secrets/journals.toml",
        "--tenant",
        tenant,
        "--sender",
        sender,
        "--recipient",
        recipient,
        "--primary-xkey",
        primary,
        "--recovery-xkey",
        recovery,
    ])
    .expect("valid clap shape")
}

#[test]
fn requires_every_explicit_operator_flag() {
    let required = [
        "--journals",
        "/run/secrets/journals.toml",
        "--tenant",
        "account",
        "--sender",
        "sender",
        "--recipient",
        "recipient",
        "--primary-xkey",
        "primary",
        "--recovery-xkey",
        "recovery",
    ];
    assert!(Cli::try_parse_from(["trogon-provider-gateway", "handoff-journal-check"]).is_err());
    for skip in (0..required.len()).step_by(2) {
        let mut argv = vec!["trogon-provider-gateway", "handoff-journal-check"];
        for (index, flag) in required.iter().enumerate() {
            if index == skip || index == skip + 1 {
                continue;
            }
            argv.push(*flag);
        }
        assert!(Cli::try_parse_from(argv).is_err(), "missing {}", required[skip]);
    }
    let args = args("account", "sender", "recipient", "primary", "recovery");
    let shown = format!("{args:?}");
    assert!(shown.contains("Args { .. }"));
    assert!(!shown.contains("sender"));
    assert!(!shown.contains("primary"));
    assert!(!shown.contains("/run/secrets"));
}

#[test]
fn refuses_malformed_shared_or_wrong_pins() {
    let tenant = account();
    let primary = xkey();
    let recovery = xkey();
    assert!(pins(&args(&tenant, "sender", "recipient", &primary, &recovery)).is_ok());

    assert!(matches!(
        pins(&args("not-an-account", "sender", "recipient", &primary, &recovery)),
        Err(HandoffJournalCheckError::Pins)
    ));
    assert!(matches!(
        pins(&args(&tenant, "bad.service", "recipient", &primary, &recovery)),
        Err(HandoffJournalCheckError::Pins)
    ));
    assert!(matches!(
        pins(&args(&tenant, "sender", "recipient", "not-a-curve-key", &recovery)),
        Err(HandoffJournalCheckError::Pins)
    ));
    assert!(matches!(
        pins(&args(&tenant, "sender", "sender", &primary, &recovery)),
        Err(HandoffJournalCheckError::Pins)
    ));
    assert!(matches!(
        pins(&args(&tenant, "sender", "recipient", &primary, &primary)),
        Err(HandoffJournalCheckError::Pins)
    ));
}
