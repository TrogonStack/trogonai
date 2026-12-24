use super::*;
use futures_executor::block_on;
use trogonai_harness_host::private_file::MemoryPrivateFiles;

fn valid_config() -> LauncherConfig {
    LauncherConfig {
        argv: vec!["/bin/sh".to_owned()],
        cwd: "/work".to_owned(),
        dimensions: Dimensions::new(24, 80).expect("24x80 is valid"),
        control_path: "/run/trogonai/control.sock".to_owned(),
        control_nonce: "a".repeat(super::super::CONTROL_NONCE_LEN),
        bootstrap_path: "/var/lib/trogonai/bootstrap".to_owned(),
        bootstrap: "#!/bin/sh\n".to_owned(),
        command_path: None,
        command: None,
    }
}

#[test]
fn a_fully_populated_config_is_valid() {
    let mut config = valid_config();
    config.command_path = Some("/var/lib/trogonai/command".to_owned());
    config.command = Some("echo hi".to_owned());
    assert_eq!(Ok(()), validate_launcher_config(&config));
}

#[test]
fn a_config_with_no_queued_command_is_valid() {
    assert_eq!(Ok(()), validate_launcher_config(&valid_config()));
}

#[test]
fn an_empty_argv_is_rejected() {
    let mut config = valid_config();
    config.argv.clear();
    assert_eq!(Err(InvalidNativeLauncherConfigError), validate_launcher_config(&config));
}

#[test]
fn a_relative_path_in_any_path_field_is_rejected() {
    let mut config = valid_config();
    config.cwd = "work".to_owned();
    assert_eq!(Err(InvalidNativeLauncherConfigError), validate_launcher_config(&config));
}

#[test]
fn a_relative_command_path_is_rejected_even_when_everything_else_is_absolute() {
    let mut config = valid_config();
    config.command_path = Some("command".to_owned());
    config.command = Some("echo hi".to_owned());
    assert_eq!(Err(InvalidNativeLauncherConfigError), validate_launcher_config(&config));
}

#[test]
fn a_control_nonce_of_the_wrong_length_is_rejected() {
    let mut config = valid_config();
    config.control_nonce = "too-short".to_owned();
    assert_eq!(Err(InvalidNativeLauncherConfigError), validate_launcher_config(&config));
}

#[test]
fn a_command_without_its_command_path_is_rejected() {
    let mut config = valid_config();
    config.command = Some("echo hi".to_owned());
    assert_eq!(Err(InvalidNativeLauncherConfigError), validate_launcher_config(&config));
}

#[test]
fn a_command_path_without_its_command_is_rejected() {
    let mut config = valid_config();
    config.command_path = Some("/var/lib/trogonai/command".to_owned());
    assert_eq!(Err(InvalidNativeLauncherConfigError), validate_launcher_config(&config));
}

#[test]
fn a_fully_populated_config_round_trips_through_json() {
    let mut config = valid_config();
    config.command_path = Some("/var/lib/trogonai/command".to_owned());
    config.command = Some("echo hi".to_owned());

    let text = serde_json::to_string(&config).expect("serializable");
    let round_tripped: LauncherConfig = serde_json::from_str(&text).expect("deserializable");
    assert_eq!(config, round_tripped);
}

#[test]
fn launcher_and_control_mode_are_recognised_only_by_their_exact_shape() {
    let launcher = vec!["trogonai-terminal".to_owned(), super::super::LAUNCHER_MODE.to_owned()];
    assert!(is_launcher_mode(&launcher));
    assert!(!is_control_mode(&launcher));

    let control = vec![
        "trogonai-terminal".to_owned(),
        super::super::CONTROL_MODE.to_owned(),
        "/run/trogonai/control.sock".to_owned(),
        "a".repeat(super::super::CONTROL_NONCE_LEN),
        "shell-ready".to_owned(),
    ];
    assert!(is_control_mode(&control));
    assert!(!is_launcher_mode(&control));

    assert!(!is_launcher_mode(&[]));
    assert!(!is_control_mode(&launcher));
    assert!(!is_launcher_mode(&[
        "trogonai-terminal".to_owned(),
        super::super::LAUNCHER_MODE.to_owned(),
        "extra".to_owned()
    ]));
}

#[test]
fn deserializing_rejects_dimensions_outside_the_valid_range_without_a_separate_check() {
    let text = "{\"argv\":[\"/bin/sh\"],\"cwd\":\"/work\",\"dimensions\":{\"rows\":0,\"columns\":80},\
\"control_path\":\"/run/trogonai/control.sock\",\"control_nonce\":\"a\",\"bootstrap_path\":\"/x\",\
\"bootstrap\":\"\",\"command_path\":null,\"command\":null}";
    assert!(serde_json::from_str::<LauncherConfig>(text).is_err());
}

#[test]
fn a_private_launcher_file_is_written_once_with_the_bytes_given() {
    let files = MemoryPrivateFiles::new();
    let path = Path::new("/var/lib/trogonai/bootstrap");

    block_on(write_private_launcher_file(&files, path, b"#!/bin/sh\n")).expect("nothing was there yet");
    assert_eq!(Some(b"#!/bin/sh\n".to_vec()), files.written(path));
}

#[test]
fn a_private_launcher_file_already_there_is_not_clobbered() {
    let files = MemoryPrivateFiles::new();
    let path = Path::new("/var/lib/trogonai/bootstrap");
    block_on(write_private_launcher_file(&files, path, b"first")).expect("first write");

    let second = block_on(write_private_launcher_file(&files, path, b"second"));

    assert!(second.is_err(), "a file already at that path is refused");
    assert_eq!(Some(b"first".to_vec()), files.written(path));
}
