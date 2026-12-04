use std::io::Write;
use std::process::{Command, Stdio};

use super::*;

fn nonce() -> SnapshotNonce {
    SnapshotNonce::from_bytes([0xab; NONCE_BYTES])
}

fn payload(nonce: &SnapshotNonce, env: &[&str], names: &[&str], replay: &str) -> Vec<u8> {
    let mut out = b"startup noise\0TROGONAISNAP:deadbeef:ENV\0".to_vec();
    out.extend_from_slice(format!("TROGONAISNAP:{}:ENV\0", nonce.as_hex()).as_bytes());
    for entry in env {
        out.extend_from_slice(entry.as_bytes());
        out.push(0);
    }
    out.extend_from_slice(format!("TROGONAISNAP:{}:NAMES\0", nonce.as_hex()).as_bytes());
    for name in names {
        out.extend_from_slice(name.as_bytes());
        out.push(0);
    }
    out.extend_from_slice(format!("TROGONAISNAP:{}:REPLAY\0", nonce.as_hex()).as_bytes());
    out.extend_from_slice(replay.as_bytes());
    out.extend_from_slice(format!("\0TROGONAISNAP:{}:END\0", nonce.as_hex()).as_bytes());
    out
}

#[test]
fn a_nonce_is_hex_and_never_printed_by_debug() {
    let nonce = SnapshotNonce::from_bytes([0x0f; NONCE_BYTES]);
    assert_eq!(nonce.as_hex(), "0f".repeat(NONCE_BYTES));
    assert_eq!(format!("{nonce:?}"), "SnapshotNonce(..)");
}

#[test]
fn the_capture_script_carries_the_nonce_on_every_marker() {
    let nonce = nonce();
    for shell in [SnapshotShell::Bash, SnapshotShell::Zsh] {
        let script = capture_script(shell, &nonce);
        assert!(!script.contains("@NONCE@"));
        for section in ["ENV", "NAMES", "REPLAY", "END"] {
            assert!(script.contains(&nonce.marker(section)), "{section}");
        }
    }
}

#[test]
fn the_capture_starts_the_way_a_user_profile_command_does() {
    let invocation = capture_invocation(Path::new("/bin/bash"), &nonce(), TargetOs::Linux).expect("bash");
    assert_eq!(
        &invocation.argv()[..4],
        &["/bin/bash", "--login", "-O", "expand_aliases"]
    );
    assert!(capture_invocation(Path::new("/bin/fish"), &nonce(), TargetOs::Linux).is_err());
}

#[test]
fn the_zsh_replay_clears_default_aliases_before_defining_functions() {
    let nonce = nonce();
    let script = capture_script(SnapshotShell::Zsh, &nonce);
    let replay_at = script.find(&nonce.marker("REPLAY")).expect("replay");
    let unalias_at = script
        .find("\\builtin unalias -a; \\builtin unalias -as")
        .expect("unalias");
    let functions_at = script.find("\\builtin functions --").expect("functions");
    assert!(replay_at < unalias_at && unalias_at < functions_at, "{script}");
}

fn start_marker() -> CommandStartMarker {
    CommandStartMarker::new(&SnapshotNonce::from_bytes([0x22; NONCE_BYTES]))
}

#[test]
fn a_replayed_function_may_replace_a_default_zsh_alias() {
    let zsh = Path::new("/bin/zsh");
    if !zsh.exists() {
        return;
    }
    let nonce = nonce();
    let script = capture_script(SnapshotShell::Zsh, &nonce);
    let start = script.find("\\builtin unalias -a").expect("unalias");
    let end = start + script[start..].find('\'').expect("closing quote");
    let replay = format!("{}\nrun-help () {{ print -r -- replayed; }}\n", &script[start..end]);
    let state = CapturedShellState::decode(&payload(&nonce, &["A=1"], &[], &replay), &nonce).expect("decodes");
    let launch = ReplayLaunch::new(zsh, &state, "run-help", start_marker()).expect("replays");
    let mut child = Command::new(&launch.argv()[0])
        .args(&launch.argv()[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("zsh runs");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(launch.script().as_bytes())
        .expect("script written");
    let out = child.wait_with_output().expect("zsh exits");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("replayed"), "{stdout} {:?}", out.stderr);
}

#[test]
fn the_zsh_capture_leaves_equals_expansion_to_the_command_prelude() {
    let script = capture_script(SnapshotShell::Zsh, &nonce());
    assert!(!script.contains("magicequalsubst equals"), "{script}");
    assert!(script.contains("magicequalsubst braceccl"), "{script}");
}

#[test]
fn a_replayed_zsh_command_turns_equals_expansion_off_after_the_replay() {
    let nonce = nonce();
    let state =
        CapturedShellState::decode(&payload(&nonce, &["A=1"], &[], "builtin setopt equals"), &nonce).expect("decodes");
    let start = || CommandStartMarker::new(&SnapshotNonce::from_bytes([0x22; NONCE_BYTES]));
    let zsh = ReplayLaunch::new(Path::new("/bin/zsh"), &state, "echo ======", start()).expect("replays");
    let script = zsh.script();
    let replay_at = script.find("builtin setopt equals").expect("replay");
    let unset_at = script.find("\\builtin unsetopt equals; ").expect("prelude");
    let command_at = script.find("eval -- 'echo ======'").expect("command");
    assert!(replay_at < unset_at && unset_at < command_at, "{script}");

    let bash = ReplayLaunch::new(Path::new("/bin/bash"), &state, "echo ======", start()).expect("replays");
    assert!(!bash.script().contains("unsetopt"));
}

#[test]
fn decoding_ignores_startup_noise_and_shell_owned_variables() {
    let nonce = nonce();
    let state = CapturedShellState::decode(
        &payload(
            &nonce,
            &["HOME=/h", "PWD=/x", "SHLVL=2", "_=/bin/env", "ZDOTDIR=/z", "EMPTY="],
            &["ll", "", "gs"],
            "alias ll='ls -l'\n",
        ),
        &nonce,
    )
    .expect("decodes");
    let variables = state.environment().variables();
    assert_eq!(variables.get("HOME").map(String::as_str), Some("/h"));
    assert_eq!(variables.get("EMPTY").map(String::as_str), Some(""));
    for owned in SHELL_OWNED_VARIABLES {
        assert!(!variables.contains_key(*owned), "{owned}");
    }
    assert_eq!(state.moved_zdotdir(), Some(Path::new("/z")));
    assert_eq!(state.names().len(), 2);
    assert_eq!(state.replay().0, "alias ll='ls -l'\n");
}

#[test]
fn decoding_refuses_a_payload_from_another_capture_or_a_broken_one() {
    let nonce = nonce();
    let other = SnapshotNonce::from_bytes([0x11; NONCE_BYTES]);
    let foreign = payload(&other, &["A=1"], &[], "");
    assert_eq!(
        CapturedShellState::decode(&foreign, &nonce),
        Err(DecodeError::MissingSection)
    );
    let malformed = payload(&nonce, &["NOEQUALS"], &[], "");
    assert_eq!(
        CapturedShellState::decode(&malformed, &nonce),
        Err(DecodeError::InvalidEntry)
    );
    let empty_key = payload(&nonce, &["=value"], &[], "");
    assert_eq!(
        CapturedShellState::decode(&empty_key, &nonce),
        Err(DecodeError::InvalidEntry)
    );
    let mut truncated = payload(&nonce, &["A=1"], &[], "replay");
    truncated.truncate(truncated.len() - 3);
    assert_eq!(
        CapturedShellState::decode(&truncated, &nonce),
        Err(DecodeError::MissingSection)
    );
}

#[test]
fn debug_output_names_sizes_not_secrets() {
    let nonce = nonce();
    let state = CapturedShellState::decode(
        &payload(&nonce, &["TOKEN=sentinel-secret-value"], &[], "secret_fn() { :; }"),
        &nonce,
    )
    .expect("decodes");
    let debug = format!("{state:?}");
    assert!(!debug.contains("sentinel-secret-value"), "{debug}");
    assert!(!debug.contains("secret_fn"), "{debug}");
    assert!(state.reveals_any_value("x sentinel-secret-value y"));
}

#[test]
fn startup_names_match_words_not_substrings() {
    let names = StartupNames(["ll".to_owned(), "gs".to_owned()].into_iter().collect());
    assert!(names.defines_any_word("ll -a"));
    assert!(names.defines_any_word("echo x|gs"));
    assert!(names.defines_any_word("$(ll)"));
    assert!(!names.defines_any_word("lls; gsx"));
}

#[test]
fn a_replayed_command_is_carried_on_stdin_after_the_start_marker() {
    let nonce = nonce();
    let state =
        CapturedShellState::decode(&payload(&nonce, &["A=1"], &[], "alias ll='ls -l'"), &nonce).expect("decodes");
    let start = CommandStartMarker::new(&SnapshotNonce::from_bytes([0x22; NONCE_BYTES]));
    let launch = ReplayLaunch::new(Path::new("/bin/zsh"), &state, "echo 'hi'", start).expect("replays");
    assert_eq!(&launch.argv()[..3], &["/bin/zsh", "-f", "-c"]);
    assert!(launch.argv().iter().all(|word| !word.contains("echo")));
    assert!(launch.argv().iter().all(|word| !word.contains("2222")));
    let script = launch.script();
    let marker_at = script.find("2222").expect("marker in script");
    let command_at = script.find("eval -- 'echo '").expect("command in script");
    assert!(script.starts_with("alias ll='ls -l'\n"));
    assert!(marker_at < command_at);
    assert!(script.ends_with(" </dev/null\n"));

    let bash = ReplayLaunch::new(
        Path::new("/usr/bin/bash"),
        &state,
        "true",
        CommandStartMarker::new(&nonce),
    )
    .expect("replays");
    assert_eq!(&bash.argv()[1..5], &["--noprofile", "--norc", "-O", "expand_aliases"]);
    assert_eq!(
        ReplayLaunch::new(Path::new("/bin/zsh"), &state, "a\0b", CommandStartMarker::new(&nonce)).map(|_| ()),
        Err(ReplayError::UnrepresentableCommand)
    );
}
