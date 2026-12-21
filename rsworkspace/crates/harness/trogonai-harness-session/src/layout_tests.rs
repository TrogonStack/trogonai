use std::time::Duration;

use trogonai_harness_host::memory::{FixedClock, FixedEntropy};

use super::*;

fn id(raw: &str) -> SessionId {
    SessionId::new(raw).expect("an identifier a directory may be called")
}

#[test]
fn a_session_lives_under_the_directory_it_was_given() {
    let sessions = Path::new("/tmp/sessions");
    assert_eq!(
        session_dir(sessions, &id("session.v3")),
        Path::new("/tmp/sessions/session.v3")
    );
    assert_eq!(
        session_json(sessions, &id("session.v3")),
        Path::new("/tmp/sessions/session.v3/session.json")
    );
    assert_eq!(summary(sessions), Path::new("/tmp/sessions/summary.json"));
}

#[test]
fn two_spellings_of_the_same_root_are_the_same_root() {
    let plain = WorkspaceRoot::new("/home/user/project").expect("an absolute root");
    for spelling in ["/home/user/project/", "/home/user/project///"] {
        assert_eq!(WorkspaceRoot::new(spelling).expect("an absolute root"), plain);
    }
}

#[test]
fn the_root_of_the_filesystem_survives_being_normalised() {
    assert_eq!(WorkspaceRoot::new("///").expect("an absolute root").as_str(), "/");
}

#[test]
fn a_root_that_depends_on_where_trogonai_was_started_is_not_a_root() {
    for raw in ["", "relative/path", ".", "..", "~/project"] {
        assert_eq!(WorkspaceRoot::new(raw), None, "{raw:?}");
    }
}

#[test]
fn a_minted_identifier_is_a_compact_url_safe_token() {
    let minted = generate_session_id(&FixedClock::new(), &FixedEntropy::repeating([0xab, 0x07]));
    assert_eq!(minted.as_str().len(), 12);
    assert_eq!(minted.as_str(), "qwerB6sHqwer");
    assert!(SessionId::new("1786460757753-1786460757753277000-ef75d8fd94fdab1").is_ok());
}

#[test]
fn a_minted_terminal_identifier_is_compact_and_path_safe() {
    let minted = generate_terminal_session_id(&FixedEntropy::zeroed());
    assert_eq!(minted.as_str().len(), TERMINAL_SESSION_ID_PREFIX.len() + 22);
    assert!(minted.as_str().starts_with(TERMINAL_SESSION_ID_PREFIX));
    assert_eq!(minted.as_str(), "shell-AAAAAAAAAAAAAAAAAAAAAA");
}

#[test]
fn two_sessions_with_different_entropy_are_still_two_sessions() {
    let clock = FixedClock::new();
    let first = generate_session_id(&clock, &FixedEntropy::zeroed());
    let second = generate_session_id(&clock, &FixedEntropy::repeating([1]));
    assert_ne!(first, second);
}

#[test]
fn a_machine_whose_clock_is_wrong_still_gets_an_identifier() {
    struct BeforeTheEpoch;
    impl trogonai_harness_host::Clock for BeforeTheEpoch {
        fn now(&self) -> std::time::SystemTime {
            std::time::SystemTime::UNIX_EPOCH - Duration::from_millis(1_500)
        }
        fn elapsed(&self) -> Duration {
            Duration::ZERO
        }
    }

    let minted = generate_session_id(&BeforeTheEpoch, &FixedEntropy::zeroed());
    assert_eq!(minted.as_str(), "AAAAAAAAAAAA");
}

#[test]
fn a_root_longer_than_a_path_may_be_is_refused() {
    let long = format!("/{}", "a".repeat(MAX_PATH_BYTES));
    assert_eq!(WorkspaceRoot::new(&long), None);
    assert!(WorkspaceRoot::new(&long[..MAX_PATH_BYTES]).is_some());
}

#[test]
fn a_recovered_session_name_is_worked_out_again_from_its_source_and_attempt() {
    let source = id("torn-source");
    let first = recovered_session_id(&source, 0);
    assert_eq!(first, recovered_session_id(&source, 0));
    assert_eq!(first.as_str().len(), 12, "the same shape a minted name has");
    assert_ne!(first, recovered_session_id(&source, 1));
    assert_ne!(first, recovered_session_id(&id("other-source"), 0));
}

#[test]
fn a_minted_identifier_never_starts_with_a_dash() {
    // A first byte from 0xf8 to 0xfb encodes to a leading `-`, which a command line reads as a flag.
    struct DashFirst(std::sync::atomic::AtomicBool);
    impl Entropy for DashFirst {
        fn fill(&self, bytes: &mut [u8]) {
            let byte = if self.0.swap(false, std::sync::atomic::Ordering::Relaxed) {
                0xf8
            } else {
                0xab
            };
            bytes.fill(byte);
        }
    }
    let minted = generate_session_id(&FixedClock::new(), &DashFirst(true.into()));
    assert_eq!(minted.as_str(), "q6urq6urq6ur");
}

#[test]
fn a_recovered_session_name_never_starts_with_a_dash() {
    // This source's first digest encodes to `-KQbAG4DytHV`.
    let recovered = recovered_session_id(&id("source-49"), 0);
    assert!(!recovered.as_str().starts_with('-'), "{recovered}");
    assert_eq!(recovered.as_str().len(), 12);
    assert_eq!(recovered, recovered_session_id(&id("source-49"), 0));
}

#[test]
fn a_recovered_session_name_without_a_leading_dash_is_the_one_it_always_was() {
    assert_eq!(recovered_session_id(&id("torn-source"), 0).as_str(), "_AdqyKRA9N6o");
}

#[test]
fn a_session_written_under_a_leading_dash_still_has_a_name() {
    assert!(SessionId::new("-KQbAG4DytHV").is_ok());
}
