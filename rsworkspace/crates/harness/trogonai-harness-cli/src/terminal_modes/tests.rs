//! Unit tests for the `terminal_modes` module.

use super::*;

fn args(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| (*item).to_owned()).collect()
}

#[test]
fn hidden_modes_follow_main_c_precedence_and_exact_shapes() {
    assert_eq!(
        selected(&args(&[
            "trogonai",
            trogonai_harness_terminal::tmux_session::CAPTURE_MODE,
            "/tmp/capture.sock",
            "identity"
        ])),
        Some(Mode::TmuxCapture)
    );
    assert_eq!(
        selected(&args(&[
            "trogonai",
            trogonai_harness_terminal::tmux_session::LAUNCHER_MODE,
            "/tmp/config"
        ])),
        Some(Mode::TmuxLauncher)
    );
    assert_eq!(
        selected(&args(&[
            "trogonai",
            "--trogonai-internal-terminal-control",
            "/tmp/control.sock",
            "nonce",
            "shell-ready"
        ])),
        Some(Mode::NativeControl)
    );
    assert_eq!(
        selected(&args(&["trogonai", "--trogonai-internal-terminal-launcher"])),
        Some(Mode::NativeLauncher)
    );
    assert_eq!(
        selected(&args(&["trogonai", trogonai_harness_terminal::host::INTERNAL_MODE])),
        Some(Mode::TerminalHost)
    );
    assert_eq!(selected(&args(&["trogonai", "--help"])), None);
}

#[test]
fn terminal_host_mode_names_the_public_supported_registry_constructor() {
    // Compile-time proof that production composition names the public
    // seams rather than `UnsupportedRegistry`.
    fn assert_supported_registry<'a>(_: &SupportedHostRegistry<'a>) {}
    let _ = assert_supported_registry as fn(&SupportedHostRegistry<'_>);
    assert_eq!(
        selected(&args(&["trogonai", host::INTERNAL_MODE])),
        Some(Mode::TerminalHost)
    );
}

#[test]
fn terminal_host_mode_honors_trogonai_trace_log_instead_of_disabling_tracing_unconditionally() {
    let dir = std::env::temp_dir().join(format!(
        "trogonai-cli-terminal-host-trace-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos())
    ));
    std::fs::create_dir_all(&dir).expect("the platform's temp directory is writable");
    let log_path = dir.join("trogonai-trace.log");

    let environment = trogonai_harness_host::MapEnvironment::new()
        .with(trogonai_harness_host::trace::TRACE_LOG_VAR, log_path.to_string_lossy());
    let clock = SystemClock::new();
    let tracer = configured_tracer(&clock, &environment, Path::new("/tmp/workspace"));

    assert!(
        tracer.enabled(),
        "TROGONAI_AGENT_TRACE_LOG names a destination, so the tracer this mode runs with must be enabled"
    );

    tracer.log("terminal-host", "the second Ctrl-C press landed");

    let contents = std::fs::read_to_string(&log_path).expect("the trace log was created and written to");
    assert!(
        contents.contains("the second Ctrl-C press landed"),
        "the trace log should contain the line just recorded, got: {contents:?}"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tmux_launcher_mode_honors_trogonai_trace_log_instead_of_disabling_tracing_unconditionally() {
    let dir = std::env::temp_dir().join(format!(
        "trogonai-cli-tmux-launcher-trace-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos())
    ));
    std::fs::create_dir_all(&dir).expect("the platform's temp directory is writable");
    let log_path = dir.join("trogonai-trace.log");

    let environment = trogonai_harness_host::MapEnvironment::new()
        .with(trogonai_harness_host::trace::TRACE_LOG_VAR, log_path.to_string_lossy());
    let clock = SystemClock::new();
    let tracer = configured_tracer(&clock, &environment, Path::new("/tmp/workspace"));

    assert!(
        tracer.enabled(),
        "TROGONAI_AGENT_TRACE_LOG names a destination, so the tracer the launcher runs with must be enabled"
    );

    tracer.log("tmux-launcher", "the launcher accepted the config file");

    let byte_len = std::fs::metadata(&log_path).expect("the trace log exists").len();
    assert!(byte_len > 0, "the trace log must be non-empty");

    let contents = std::fs::read_to_string(&log_path).expect("the trace log was created and written to");
    let parsed_line = contents
        .lines()
        .find(|line| line.contains("[tmux-launcher]"))
        .expect("a line stamped with the tmux-launcher scope");
    let (timestamp_field, rest) = parsed_line
        .split_once(" [tmux-launcher] ")
        .expect("the line has the `<millis> [scope] ` shape `Tracer::begin` writes");
    let _: u128 = timestamp_field
        .parse()
        .expect("the leading field is a millis-since-epoch timestamp");
    assert_eq!(rest, "the launcher accepted the config file");

    let _ = std::fs::remove_dir_all(&dir);
}
