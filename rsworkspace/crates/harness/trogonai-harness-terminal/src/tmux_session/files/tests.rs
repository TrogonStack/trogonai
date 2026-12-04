use futures_executor::block_on;
use trogonai_harness_host::background_process::{BackgroundProcessError, UnavailableProcesses};
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem};
use trogonai_harness_host::private_file::MemoryPrivateFiles;

use super::*;

fn seams<'a>(
    files: &'a MemoryFileSystem,
    private_files: &'a MemoryPrivateFiles,
    processes: &'a dyn BackgroundProcesses,
    timer: &'a FixedTimer,
) -> FileSeams<'a> {
    FileSeams {
        files,
        private_files,
        processes,
        timer,
    }
}

fn sample_paths() -> Paths {
    Paths::init("/var/lib/trogonai", "/run/trogonai", "0123456789abcdef0123456789abcdef").expect("valid identity")
}

fn sample_config() -> LauncherConfig {
    LauncherConfig {
        argv: vec!["tmux".to_owned()],
        cwd: "/home/trogonai".to_owned(),
        control_path: "/run/trogonai/control.sock".to_owned(),
        control_nonce: "0".repeat(super::super::CONTROL_NONCE_LEN),
        bootstrap_path: "/var/lib/trogonai/bootstrap".to_owned(),
        bootstrap: "#!/bin/sh\n".to_owned(),
        command_path: None,
        command: None,
        interactive_source: Some("login shell".to_owned()),
        tmux_socket: "/run/trogonai/tmux.sock".to_owned(),
        tmux_target: "trogonai-0123456789abcdef0123456789abcdef:terminal.0".to_owned(),
        lifecycle_path: "/var/lib/trogonai/lifecycle.bin".to_owned(),
        shell_identity_path: "/var/lib/trogonai/shell-identity.json".to_owned(),
        manifest_ready_path: "/var/lib/trogonai/manifest-ready".to_owned(),
        release_path: "/var/lib/trogonai/release".to_owned(),
        command_release_path: "/var/lib/trogonai/command-release".to_owned(),
    }
}

#[test]
fn a_launcher_config_round_trips_through_a_private_file() {
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = UnavailableProcesses;
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let path = Path::new("/var/lib/trogonai/tmux-config.json");

    block_on(write_launcher_config(&seams, path, &sample_config())).expect("writes");

    let written = private_files.written(path).expect("something was written");
    let round_tripped: LauncherConfig = serde_json::from_slice(&written).expect("valid json");
    assert_eq!(sample_config(), round_tripped);
}

#[test]
fn a_launcher_config_too_large_to_write_is_refused_before_the_write() {
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = UnavailableProcesses;
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let path = Path::new("/var/lib/trogonai/tmux-config.json");
    let mut config = sample_config();
    config.bootstrap = "x".repeat(super::super::MAX_LAUNCHER_CONFIG_BYTES);

    let result = block_on(write_launcher_config(&seams, path, &config));

    assert!(matches!(
        result,
        Err(WriteLauncherConfigError::TooLarge(TmuxLauncherConfigTooLargeError))
    ));
    assert_eq!(None, private_files.written(path));
}

fn sample_manifest() -> ManifestWire {
    ManifestWire {
        schema_version: 1,
        backend_identity: "0123456789abcdef0123456789abcdef".to_owned(),
        session_name: "trogonai-0123456789abcdef0123456789abcdef".to_owned(),
        pane_id: "%1".to_owned(),
        pane_pid: "4242".to_owned(),
        pane_process_token: "macos:0123456789abcdef0123456789abcdef:1700000000:1".to_owned(),
    }
}

#[test]
fn a_manifest_written_and_loaded_back_round_trips() {
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = UnavailableProcesses;
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let path = Path::new("/var/lib/trogonai/tmux-manifest.json");

    block_on(write_manifest(&seams, path, &sample_manifest())).expect("writes");
    let written = private_files.written(path).expect("something was written");

    let manifest_files = MemoryFileSystem::new().with_bytes(path.to_str().expect("utf8 path"), written);
    let loaded = block_on(load_manifest(&manifest_files, path)).expect("well formed manifest");
    assert_eq!(sample_manifest(), loaded);
}

#[test]
fn loading_a_manifest_that_was_never_written_is_reported_as_missing() {
    let files = MemoryFileSystem::new();
    let paths = sample_paths();

    let result = block_on(load_owned_manifest(&files, &paths, "0123456789abcdef0123456789abcdef"));

    assert!(matches!(result, Err(LoadOwnedManifestError::Missing)));
}

#[test]
fn loading_a_manifest_for_a_different_backend_is_reported_as_replaced() {
    let manifest = sample_manifest();
    let text = serde_json::to_string(&manifest).expect("serializable");
    let paths = sample_paths();
    let files = MemoryFileSystem::new().with_file(paths.manifest.as_str(), text.as_str());

    let result = block_on(load_owned_manifest(&files, &paths, "fedcba9876543210fedcba9876543210"));

    assert!(matches!(result, Err(LoadOwnedManifestError::Replaced)));
}

#[test]
fn loading_this_backends_own_manifest_succeeds() {
    let manifest = sample_manifest();
    let text = serde_json::to_string(&manifest).expect("serializable");
    let paths = sample_paths();
    let files = MemoryFileSystem::new().with_file(paths.manifest.as_str(), text.as_str());

    let loaded = block_on(load_owned_manifest(&files, &paths, "0123456789abcdef0123456789abcdef"))
        .expect("this backend owns this manifest");
    assert_eq!(manifest, loaded);
}

#[test]
fn writing_lifecycle_frames_creates_then_appends_to_the_same_history() {
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = UnavailableProcesses;
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let path = Path::new("/var/lib/trogonai/tmux-lifecycle.bin");

    block_on(write_lifecycle(&seams, path, LifecycleKind::Prepared, 0)).expect("first frame");
    let after_first = private_files.written(path).expect("written");
    assert_eq!(super::super::LIFECYCLE_FRAME_BYTES, after_first.len());

    let files_with_first = MemoryFileSystem::new().with_bytes(path.to_str().expect("utf8 path"), after_first.clone());
    let seams_second = FileSeams {
        files: &files_with_first,
        private_files: &private_files,
        processes: &processes,
        timer: &timer,
    };
    block_on(write_lifecycle(&seams_second, path, LifecycleKind::ShellReady, 0)).expect("second frame");
    let after_second = private_files.written(path).expect("written");
    assert_eq!(2 * super::super::LIFECYCLE_FRAME_BYTES, after_second.len());
    let frames = decode_lifecycle_frames(&after_second).expect("well formed history");
    assert_eq!(LifecycleKind::Prepared, frames[0].kind);
    assert_eq!(LifecycleKind::ShellReady, frames[1].kind);
}

#[test]
fn a_lifecycle_history_already_at_its_cap_refuses_another_frame() {
    let full = vec![0u8; super::super::MAX_LIFECYCLE_BYTES];
    let path = Path::new("/var/lib/trogonai/tmux-lifecycle.bin");
    let files = MemoryFileSystem::new().with_bytes(path.to_str().expect("utf8 path"), full);
    let private_files = MemoryPrivateFiles::new();
    let processes = UnavailableProcesses;
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);

    let result = block_on(write_lifecycle(&seams, path, LifecycleKind::ShellReady, 0));

    assert!(matches!(
        result,
        Err(WriteLifecycleError::TooLarge(TmuxLifecycleTooLargeError))
    ));
}

struct Capturing(Result<trogonai_harness_types::ProcessInstanceToken, BackgroundProcessError>);

impl BackgroundProcesses for Capturing {
    fn capture_token(
        &self,
        _pid: &str,
    ) -> Result<trogonai_harness_types::ProcessInstanceToken, BackgroundProcessError> {
        self.0.clone()
    }
}

#[test]
fn a_shell_identity_written_and_loaded_back_round_trips() {
    let token: trogonai_harness_types::ProcessInstanceToken = "macos:0123456789abcdef0123456789abcdef:1700000000:1"
        .parse()
        .expect("well formed token");
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = Capturing(Ok(token.clone()));
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let path = Path::new("/var/lib/trogonai/tmux-shell-identity.json");

    block_on(write_shell_identity(&seams, path, 4242)).expect("writes");

    let written = private_files.written(path).expect("something was written");
    let identity_files = MemoryFileSystem::new().with_bytes(path.to_str().expect("utf8 path"), written);
    let loaded = block_on(load_shell_identity(&identity_files, path)).expect("well formed identity");
    assert_eq!(4242, loaded.pid);
    assert_eq!(token, loaded.process_token);
}

#[test]
fn a_pid_whose_token_cannot_be_captured_is_not_written() {
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = Capturing(Err(BackgroundProcessError::ProcessNotFound));
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let path = Path::new("/var/lib/trogonai/tmux-shell-identity.json");

    let result = block_on(write_shell_identity(&seams, path, 4242));

    assert!(matches!(
        result,
        Err(WriteShellIdentityError::Capture(
            BackgroundProcessError::ProcessNotFound
        ))
    ));
    assert_eq!(None, private_files.written(path));
}

#[test]
fn a_lifecycle_history_read_back_decodes_the_frames_it_holds() {
    let path = Path::new("/var/lib/trogonai/tmux-lifecycle.bin");
    let mut bytes = encode_lifecycle_frame(LifecycleKind::Prepared, 0).to_vec();
    bytes.extend_from_slice(&encode_lifecycle_frame(LifecycleKind::StartupFailed, 0));
    let files = MemoryFileSystem::new().with_bytes(path.to_str().expect("utf8 path"), bytes);

    let frames = block_on(read_lifecycle(&files, path)).expect("well formed history");

    assert_eq!(2, frames.len());
    assert_eq!(LifecycleKind::Prepared, frames[0].kind);
    assert_eq!(LifecycleKind::StartupFailed, frames[1].kind);
}

#[test]
fn creating_a_private_signal_writes_the_expected_marker_byte() {
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = UnavailableProcesses;
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let path = Path::new("/var/lib/trogonai/tmux-release");

    block_on(create_private_signal(&seams, path)).expect("writes");

    assert_eq!(b"1".to_vec(), private_files.written(path).expect("written"));
}

#[test]
fn waiting_for_a_signal_that_already_exists_returns_immediately_and_deletes_it() {
    let path = Path::new("/var/lib/trogonai/tmux-release");
    let files = MemoryFileSystem::new().with_file(path.to_str().expect("utf8 path"), "1");
    let private_files = MemoryPrivateFiles::new();
    let processes = UnavailableProcesses;
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);

    block_on(wait_for_signal(&seams, path)).expect("the signal is already there");

    assert!(!block_on(files.exists(path)));
}

#[test]
fn a_cancelled_wait_before_a_deadline_stops_rather_than_polling_forever() {
    let path = Path::new("/var/lib/trogonai/tmux-release");
    let files = MemoryFileSystem::new();
    let private_files = MemoryPrivateFiles::new();
    let processes = UnavailableProcesses;
    let timer = FixedTimer::default();
    let seams = seams(&files, &private_files, &processes, &timer);
    let clock = FixedClock::new();
    let deadline = PeerDeadline::init(60_000, &clock, &trogonai_harness_host::NoEnvironment);
    let cancel = CancelToken::new();
    cancel.cancel();

    let result = block_on(wait_for_signal_before_deadline(&seams, &clock, path, deadline, &cancel));

    assert!(matches!(
        result,
        Err(WaitForSignalError::Cancelled(TmuxPeerCancelledError))
    ));
}

#[test]
fn cleanup_files_deletes_every_known_artifact() {
    let paths = sample_paths();
    let mut files = MemoryFileSystem::new();
    for path in artifact_paths(&paths) {
        files = files.with_file(path, "");
    }

    block_on(cleanup_files(&files, &paths));

    for path in artifact_paths(&paths) {
        assert!(!block_on(files.exists(Path::new(path))));
    }
}

#[test]
fn cleanup_files_checked_treats_an_already_missing_artifact_as_success() {
    let paths = sample_paths();
    let files = MemoryFileSystem::new();

    block_on(cleanup_files_checked(&files, &paths)).expect("nothing to delete is not a failure");
}
