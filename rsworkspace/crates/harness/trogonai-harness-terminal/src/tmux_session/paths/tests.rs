use super::*;

const IDENTITY: &str = "0123456789abcdef0123456789abcdef";

#[test]
fn valid_backend_identity_accepts_only_32_lowercase_hex_digits() {
    assert!(valid_backend_identity(&IDENTITY[..32]));
    assert!(!valid_backend_identity(&IDENTITY[..31]));
    assert!(!valid_backend_identity(&IDENTITY[..32].to_uppercase()));
    assert!(!valid_backend_identity("not-hex-at-all-not-hex-at-all-x"));
}

#[test]
fn an_invalid_backend_identity_is_refused_before_any_path_is_built() {
    assert_eq!(
        Err(InvalidTmuxBackendIdentityError),
        Paths::init("/var/lib/trogonai", "/run/trogonai", "too-short")
    );
}

#[test]
fn tmux_paths_keep_artifacts_durable_and_the_socket_transport_scoped() {
    let identity = &IDENTITY[..32];
    let paths = Paths::init("/var/lib/trogonai", "/run/trogonai", identity).expect("valid identity");

    assert_eq!("/run/trogonai/tmux.sock", paths.socket);
    assert_eq!(format!("trogonai-{identity}"), paths.session_name);
    assert_eq!(format!("trogonai-{identity}:terminal.0"), paths.target);
    assert_eq!(
        format!("/tmp/trogonai-tmux-marker-{identity}.sock"),
        paths.marker_socket
    );
    assert_eq!(
        format!("/tmp/trogonai-tmux-capture-{identity}.sock"),
        paths.capture_socket
    );
    for artifact in [
        &paths.config,
        &paths.lifecycle,
        &paths.shell_identity,
        &paths.manifest,
        &paths.manifest_ready,
        &paths.release,
        &paths.command_release,
        &paths.bootstrap,
        &paths.command,
    ] {
        assert!(artifact.starts_with("/var/lib/trogonai/"));
        assert!(!artifact.starts_with("/run/trogonai"));
    }
}
