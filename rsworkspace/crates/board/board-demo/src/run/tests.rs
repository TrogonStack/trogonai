#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;

use super::{Outcome, log_tail};
use crate::constants::NONCE_PREFIX;
use crate::model::Seen;

fn outcome(answer: &str, read_file_offered: bool) -> Outcome {
    Outcome {
        task: "task".to_owned(),
        state: "completed".to_owned(),
        answers: vec![answer.to_owned()],
        seen: Seen {
            requests: 1,
            read_file_offered,
            read_file_called: false,
        },
        nonce: "abc123".to_owned(),
        codename: "cobalt-xyz".to_owned(),
        run_dir: PathBuf::new(),
    }
}

#[test]
fn passes_when_the_answer_quotes_the_task_id_and_codename() {
    let answer = format!("Task {NONCE_PREFIX}abc123 is done. Codename cobalt-xyz.");
    assert!(outcome(&answer, true).verify().is_ok());
}

#[test]
fn fails_without_the_codename_even_when_read_file_was_not_offered() {
    let answer = format!("Task {NONCE_PREFIX}abc123 is done.");
    let err = outcome(&answer, false).verify().unwrap_err().to_string();
    assert!(err.contains("cobalt-xyz"), "{err}");
}

#[test]
fn log_tail_keeps_a_short_log_whole() {
    assert_eq!(log_tail("a\nb\n", 5), "a\nb");
}

#[test]
fn log_tail_keeps_the_last_lines_and_counts_the_rest() {
    assert_eq!(log_tail("a\nb\nc\nd\n", 2), "[2 earlier lines left out]\nc\nd");
}

#[cfg(unix)]
#[test]
fn agent_settings_are_private_without_relying_on_the_callers_umask() {
    let home = tempfile::tempdir().expect("a temporary home");
    super::write_agent_settings(home.path(), "http://127.0.0.1:12345/v1").expect("the demo settings are written");
    let profile = home.path().join(".trogonai-agent");
    let settings = profile.join("settings.json");
    assert_eq!(
        std::fs::metadata(profile)
            .expect("the profile exists")
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&settings)
            .expect("the settings exist")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let document: serde_json::Value =
        serde_json::from_slice(&std::fs::read(settings).expect("the settings are readable"))
            .expect("valid settings JSON");
    assert_eq!(document["providers"]["demo"]["base_url"], "http://127.0.0.1:12345/v1");
    assert_eq!(document["models"]["demo"], crate::constants::MODEL);
}

#[test]
fn agent_settings_refuse_to_overwrite_an_existing_file() {
    let home = tempfile::tempdir().expect("a temporary home");
    let profile = home.path().join(".trogonai-agent");
    std::fs::create_dir(&profile).expect("the profile directory is created");
    let settings = profile.join("settings.json");
    std::fs::write(&settings, b"keep these settings").expect("the prior settings are written");

    let error = super::write_agent_settings(home.path(), "http://127.0.0.1:12345/v1")
        .expect_err("the demo must not replace a file it did not create");
    assert_eq!(
        error
            .downcast_ref::<std::io::Error>()
            .expect("a filesystem refusal")
            .kind(),
        std::io::ErrorKind::AlreadyExists
    );
    assert_eq!(
        std::fs::read(settings).expect("the prior settings are readable"),
        b"keep these settings"
    );
}
