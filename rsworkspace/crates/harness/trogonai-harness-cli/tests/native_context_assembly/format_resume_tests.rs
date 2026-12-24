//! Paired cold-resume experiment using the native ACP process and real shell tool.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use super::*;
use std::fs;

const SAMPLE: &str = "fn demo(first_argument: usize, second_argument: usize, third_argument: usize) {}\n";
const SUMMARY: &str = "The initial single-file format check passed before the session closed.";
const RECORD: &str = "python3 -I format_receipt.py record";
const RECHECK: &str = "python3 -I format_receipt.py check";
const REVALIDATE: &str = "python3 -I format_receipt.py resume";

fn observation(request: &Value, call: &str) -> Value {
    let tool = messages(request)
        .into_iter()
        .find(|message| message.role == "tool" && message.tool_call_id.as_deref() == Some(call))
        .expect("tool result in the provider request");
    let envelope: Value = serde_json::from_str(&tool.text).expect("shell result envelope");
    assert_eq!(envelope["state"], "completed", "{envelope}");
    assert_eq!(envelope["exit_code"], 0, "{envelope}");
    let output = envelope["output_delta"].as_str().expect("shell output");
    let value = output
        .trim_end()
        .strip_prefix("FORMAT_OBSERVATION=")
        .expect("formatter observation");
    serde_json::from_str(value).expect("JSON observation")
}

#[derive(Clone, Copy, Debug)]
enum Change {
    None,
    Unrelated,
    SameSizeEdit,
    FormattedEdit,
    Config,
    MissingSource,
    MissingConfig,
    MissingFormatter,
    UnsupportedConfig,
    TornReceipt,
    RestoredBytes,
}

impl Change {
    fn apply(self, profile: &Profile) {
        let workspace = profile.workspace();
        let source = workspace.join("sample.rs");
        match self {
            Self::None => (),
            Self::Unrelated => fs::write(workspace.join("notes.txt"), "changed").unwrap(),
            Self::SameSizeEdit => {
                let edit = SAMPLE.replace(") {}", "){} ");
                assert_eq!(edit.len(), SAMPLE.len());
                fs::write(source, edit).unwrap();
            }
            Self::FormattedEdit => fs::write(source, "fn other() {}\n").unwrap(),
            Self::Config => fs::write(workspace.join("rustfmt.toml"), "max_width = 35\n").unwrap(),
            Self::MissingSource => fs::remove_file(source).unwrap(),
            Self::MissingConfig => fs::remove_file(workspace.join("rustfmt.toml")).unwrap(),
            Self::MissingFormatter => fs::write(
                profile.home().join("formatter-path"),
                workspace.join("absent-formatter").to_str().unwrap(),
            )
            .unwrap(),
            Self::UnsupportedConfig => fs::write(workspace.join("rustfmt.toml"), "edition = \"2024\"\n").unwrap(),
            Self::TornReceipt => fs::write(profile.home().join("format-receipt.json"), "{").unwrap(),
            Self::RestoredBytes => {
                fs::remove_file(&source).unwrap();
                fs::write(source, SAMPLE).unwrap();
            }
        }
    }
}

/// The formatter is part of the experimental inputs. Resolve the installed
/// binary once because rustup's proxy reads HOME, which ACP isolates.
fn formatter() -> String {
    let output = Command::new("rustup").args(["which", "rustfmt"]).output().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

fn reopen(profile: &Profile, session: &str) -> AcpClient {
    let workspace = profile.workspace();
    let mut client = AcpClient::spawn(profile, &workspace);
    let loaded = client.call(
        "session/load",
        json!({"sessionId":session,"cwd":workspace,"mcpServers":[]}),
    );
    assert!(loaded.get("error").is_none(), "{loaded}");
    client
}

fn shell_probe(id: &'static str, command: &'static str) -> Reply {
    Reply::Tool {
        id,
        name: "shell_session",
        arguments: json!({"action":"run", "command":command, "profile":"clean", "yield_time_ms":20000}),
    }
}

fn resume(change: Change, command: &'static str, formatter: &str) -> Value {
    let provider = Provider::new(vec![
        shell_probe("capture", RECORD),
        Reply::Text("Initial check completed."),
        Reply::Text("Ready to resume."),
        Reply::Text(SUMMARY),
        shell_probe("verify", command),
        Reply::Text("Observation received."),
    ]);
    let profile = Profile::new("format-resume", Some(provider.url()), false);
    let workspace = profile.workspace();
    fs::write(workspace.join("sample.rs"), SAMPLE).unwrap();
    fs::write(workspace.join("rustfmt.toml"), "max_width = 100\n").unwrap();
    fs::write(
        workspace.join("format_receipt.py"),
        include_bytes!("../fixtures/format_receipt.py"),
    )
    .unwrap();
    fs::write(profile.home().join("formatter-path"), formatter).unwrap();

    let mut client = AcpClient::spawn(&profile, &workspace);
    let session = client.new_session(&workspace);
    client.prompt(&session, "Check the formatting of sample.rs.");
    let captured = observation(&provider.request(1), "capture");
    assert_eq!(captured["result"], "pass");
    assert!(captured["receipt"].is_object());
    fs::write(
        profile.home().join("format-receipt.json"),
        captured["receipt"].to_string(),
    )
    .unwrap();
    client.prompt(&session, "Keep this task available for later.");
    // Fresh ACP sessions use the event log. Loading selects the conversation
    // writer that can persist the cut and its retained suffix.
    drop(client);
    let mut client = reopen(&profile, &session);
    client.prompt(&session, "/compact");
    drop(client);
    change.apply(&profile);

    let mut client = reopen(&profile, &session);
    client.prompt(&session, "Does the earlier formatting check cover this snapshot?");
    let requests = provider.requests();
    assert_eq!(requests.len(), 6, "expected two model calls after reopening");
    assert!(
        messages(&requests[4])
            .iter()
            .any(|message| message.text.contains(SUMMARY)),
        "reopened request is missing the compacted history"
    );
    observation(&requests[5], "verify")
}

#[test]
#[ignore = "paired research experiment requiring native rustfmt, python3 and loopback"]
fn a_compacted_format_receipt_agrees_with_a_fresh_check_after_external_changes() {
    let formatter = formatter();
    for (change, expected, reason, changed) in [
        (Change::None, "pass", "matched prior pass", None),
        (Change::Unrelated, "pass", "matched prior pass", None),
        (Change::SameSizeEdit, "failed", "ran formatter", Some("source")),
        (Change::FormattedEdit, "pass", "ran formatter", Some("source")),
        (Change::Config, "failed", "ran formatter", Some("config")),
        (Change::MissingSource, "unknown", "input unavailable", None),
        (Change::MissingConfig, "unknown", "input unavailable", None),
        (Change::MissingFormatter, "unknown", "input unavailable", None),
        (Change::UnsupportedConfig, "unknown", "unsupported config", None),
        (Change::TornReceipt, "pass", "ran formatter", None),
        (Change::RestoredBytes, "pass", "matched prior pass", None),
    ] {
        let baseline = resume(change, RECHECK, &formatter);
        let candidate = resume(change, REVALIDATE, &formatter);
        assert_eq!(baseline["result"], expected, "baseline {change:?}: {baseline}");
        assert_eq!(candidate["result"], baseline["result"], "{change:?}: {candidate}");
        assert_eq!(candidate["reason"], reason, "{change:?}: {candidate}");
        if let Some(input) = changed {
            assert_eq!(candidate["changed"], json!([input]));
        }
        eprintln!("{change:?} baseline={baseline} revalidated={candidate}");
    }
}
