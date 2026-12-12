use super::*;
use std::io;

fn arguments(enabled: bool) -> Vec<OsString> {
    let mut args = vec!["--managed-wasm-guest".into(), "--interface".into(), "en0".into()];
    if enabled {
        args.push("--boot-diagnostics".into());
    }
    args
}

#[test]
fn opt_in_emits_only_fixed_phase_markers() -> Result<(), Box<dyn std::error::Error>> {
    let diagnostic = BootDiagnostic::from_arguments(&arguments(true)).ok_or("explicit diagnostic arguments refused")?;
    let mut sink = Vec::new();
    for phase in [Phase::HelperEntry, Phase::FilesystemReady, Phase::NetworkReady] {
        diagnostic.emit(phase, &mut sink);
    }
    assert_eq!(sink, b"TROGON_SANDBOX_GUEST_PHASE helper_entry\nTROGON_SANDBOX_GUEST_PHASE filesystem_ready\nTROGON_SANDBOX_GUEST_PHASE network_ready\n");
    Ok(())
}

#[test]
fn original_arguments_are_silent_and_unknown_or_duplicate_flags_refused() -> Result<(), Box<dyn std::error::Error>> {
    let diagnostic = BootDiagnostic::from_arguments(&arguments(false)).ok_or("original managed arguments refused")?;
    let mut sink = Vec::new();
    diagnostic.emit(Phase::HelperEntry, &mut sink);
    assert!(sink.is_empty());
    for args in [
        vec![],
        vec!["--boot-diagnostics".into()],
        vec!["--managed-wasm-guest".into(), "--interface".into(), "en1".into()],
    ] {
        assert!(BootDiagnostic::from_arguments(&args).is_none());
    }
    let mut duplicate = arguments(true);
    duplicate.push("--boot-diagnostics".into());
    assert!(BootDiagnostic::from_arguments(&duplicate).is_none());
    let mut unknown = arguments(false);
    unknown.push("--unknown".into());
    assert!(BootDiagnostic::from_arguments(&unknown).is_none());
    Ok(())
}

#[test]
fn actor_selection_comes_only_from_explicit_helper_flag() -> Result<(), Box<dyn std::error::Error>> {
    for enabled in [false, true] {
        let diagnostic =
            BootDiagnostic::from_arguments(&arguments(enabled)).ok_or("managed diagnostic arguments refused")?;
        let mut command = Command::new("not-executed");
        command.env(ACTOR_ENV, if enabled { "0" } else { "1" });
        diagnostic.configure_actor(&mut command);
        assert_eq!(
            command.get_envs().collect::<Vec<_>>(),
            vec![(
                std::ffi::OsStr::new(ACTOR_ENV),
                Some(std::ffi::OsStr::new(if enabled { "1" } else { "0" }))
            )]
        );
    }
    Ok(())
}

#[test]
fn diagnostic_sink_failure_cannot_fail_boot_setup() -> Result<(), Box<dyn std::error::Error>> {
    struct Broken;
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
    }
    let diagnostic = BootDiagnostic::from_arguments(&arguments(true)).ok_or("managed diagnostic arguments refused")?;
    diagnostic.emit(Phase::NetworkReady, &mut Broken);
    Ok(())
}
