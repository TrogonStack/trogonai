use super::*;

fn valid_config() -> LauncherConfig {
    LauncherConfig {
        argv: vec!["tmux".to_owned()],
        cwd: "/work".to_owned(),
        control_path: "/run/trogonai/control.sock".to_owned(),
        control_nonce: "a".repeat(super::super::CONTROL_NONCE_LEN),
        bootstrap_path: "/var/lib/trogonai/bootstrap".to_owned(),
        bootstrap: "#!/bin/sh\n".to_owned(),
        command_path: None,
        command: None,
        interactive_source: Some("login shell".to_owned()),
        tmux_socket: "/run/trogonai/tmux.sock".to_owned(),
        tmux_target: "trogonai-session:terminal.0".to_owned(),
        lifecycle_path: "/var/lib/trogonai/lifecycle.bin".to_owned(),
        shell_identity_path: "/var/lib/trogonai/shell-identity.json".to_owned(),
        manifest_ready_path: "/var/lib/trogonai/manifest-ready".to_owned(),
        release_path: "/var/lib/trogonai/release".to_owned(),
        command_release_path: "/var/lib/trogonai/command-release".to_owned(),
    }
}

#[test]
fn a_fully_populated_config_is_valid() {
    let mut config = valid_config();
    config.command_path = Some("/var/lib/trogonai/command".to_owned());
    config.command = Some("echo hi".to_owned());
    config.interactive_source = None;
    assert_eq!(Ok(()), validate_launcher_config(&config));
}

#[test]
fn an_interactive_config_with_no_command_is_valid() {
    assert_eq!(Ok(()), validate_launcher_config(&valid_config()));
}

#[test]
fn an_empty_argv_is_rejected() {
    let mut config = valid_config();
    config.argv.clear();
    assert_eq!(Err(InvalidTmuxLauncherConfigError), validate_launcher_config(&config));
}

#[test]
fn a_relative_path_in_any_path_field_is_rejected() {
    let mut config = valid_config();
    config.cwd = "work".to_owned();
    assert_eq!(Err(InvalidTmuxLauncherConfigError), validate_launcher_config(&config));
}

#[test]
fn a_relative_command_path_is_rejected_even_when_everything_else_is_absolute() {
    let mut config = valid_config();
    config.command_path = Some("command".to_owned());
    config.command = Some("echo hi".to_owned());
    config.interactive_source = None;
    assert_eq!(Err(InvalidTmuxLauncherConfigError), validate_launcher_config(&config));
}

#[test]
fn an_empty_tmux_target_is_rejected() {
    let mut config = valid_config();
    config.tmux_target = String::new();
    assert_eq!(Err(InvalidTmuxLauncherConfigError), validate_launcher_config(&config));
}

#[test]
fn a_control_nonce_of_the_wrong_length_is_rejected() {
    let mut config = valid_config();
    config.control_nonce = "too-short".to_owned();
    assert_eq!(Err(InvalidTmuxLauncherConfigError), validate_launcher_config(&config));
}

#[test]
fn a_command_without_its_command_path_is_rejected() {
    let mut config = valid_config();
    config.command = Some("echo hi".to_owned());
    config.interactive_source = None;
    assert_eq!(Err(InvalidTmuxLauncherConfigError), validate_launcher_config(&config));
}

#[test]
fn a_command_together_with_an_interactive_source_is_rejected() {
    let mut config = valid_config();
    config.command_path = Some("/var/lib/trogonai/command".to_owned());
    config.command = Some("echo hi".to_owned());
    assert_eq!(Err(InvalidTmuxLauncherConfigError), validate_launcher_config(&config));
}

#[test]
fn an_absent_command_without_an_interactive_source_is_rejected() {
    let mut config = valid_config();
    config.interactive_source = None;
    assert_eq!(Err(InvalidTmuxLauncherConfigError), validate_launcher_config(&config));
}

#[test]
fn a_fully_populated_config_round_trips_and_pins_its_exact_json_text() {
    let mut config = valid_config();
    config.command_path = Some("/var/lib/trogonai/command".to_owned());
    config.command = Some("echo hi".to_owned());
    config.interactive_source = None;

    let text = serde_json::to_string(&config).expect("serializable");
    let expected = format!(
        "{{\"argv\":[\"tmux\"],\"cwd\":\"/work\",\"control_path\":\"/run/trogonai/control.sock\",\
\"control_nonce\":\"{}\",\"bootstrap_path\":\"/var/lib/trogonai/bootstrap\",\
\"bootstrap\":\"#!/bin/sh\\n\",\"command_path\":\"/var/lib/trogonai/command\",\
\"command\":\"echo hi\",\"interactive_source\":null,\"tmux_socket\":\"/run/trogonai/tmux.sock\",\
\"tmux_target\":\"trogonai-session:terminal.0\",\"lifecycle_path\":\"/var/lib/trogonai/lifecycle.bin\",\
\"shell_identity_path\":\"/var/lib/trogonai/shell-identity.json\",\
\"manifest_ready_path\":\"/var/lib/trogonai/manifest-ready\",\"release_path\":\"/var/lib/trogonai/release\",\
\"command_release_path\":\"/var/lib/trogonai/command-release\"}}",
        "a".repeat(super::super::CONTROL_NONCE_LEN)
    );
    assert_eq!(expected, text);

    let round_tripped: LauncherConfig = serde_json::from_str(&text).expect("deserializable");
    assert_eq!(config, round_tripped);
}

#[test]
fn a_config_with_every_optional_field_absent_pins_explicit_json_nulls() {
    let config = valid_config();
    let text = serde_json::to_string(&config).expect("serializable");
    assert!(text.contains("\"command_path\":null"));
    assert!(text.contains("\"command\":null"));
    assert!(text.contains("\"interactive_source\":\"login shell\""));

    let round_tripped: LauncherConfig = serde_json::from_str(&text).expect("deserializable");
    assert_eq!(config, round_tripped);
}

#[test]
fn quote_shell_word_escapes_embedded_single_quotes() {
    assert_eq!("'hello'", quote_shell_word("hello"));
    assert_eq!("'it'\\''s'", quote_shell_word("it's"));
    assert_eq!("'/tmp/a'\\''b'", quote_shell_word("/tmp/a'b"));
}

#[test]
fn launcher_and_capture_mode_are_recognised_only_by_their_exact_shape() {
    let launcher = vec![
        "trogonai-terminal".to_owned(),
        super::super::LAUNCHER_MODE.to_owned(),
        "identity".to_owned(),
    ];
    assert!(is_launcher_mode(&launcher));
    assert!(!is_capture_mode(&launcher));

    let capture = vec![
        "trogonai-terminal".to_owned(),
        super::super::CAPTURE_MODE.to_owned(),
        "identity".to_owned(),
        "request".to_owned(),
    ];
    assert!(is_capture_mode(&capture));
    assert!(!is_launcher_mode(&capture));

    assert!(!is_launcher_mode(&[]));
    assert!(!is_capture_mode(&launcher));
}
