use super::*;

#[test]
fn only_macos_can_confine_the_commands_it_spawns() {
    let macos = Capabilities::for_target(Target::Native(OperatingSystem::MacOs));
    assert!(macos.os_sandbox);
    assert!(macos.background_processes);
    assert!(macos.url_open);
    assert!(macos.native_url_open);
    assert_eq!(macos.terminal, TerminalSupport::Supported);

    let linux = Capabilities::for_target(Target::Native(OperatingSystem::Linux));
    assert!(!linux.os_sandbox);
    assert!(linux.background_processes);
    assert!(linux.url_open);
    assert_eq!(linux.terminal, TerminalSupport::Supported);
}

#[test]
fn a_platform_that_opens_urls_does_not_always_open_them_itself() {
    let linux = Capabilities::for_target(Target::Native(OperatingSystem::Linux));
    assert!(
        linux.url_open && !linux.native_url_open,
        "xdg-open is a helper, not the platform"
    );
}

#[test]
fn a_platform_without_a_pty_gets_no_background_processes_either() {
    for os in [OperatingSystem::Windows, OperatingSystem::Wasi] {
        let capabilities = Capabilities::for_target(Target::Native(os));
        assert!(!capabilities.background_processes, "{os:?}");
        assert!(!capabilities.url_open, "{os:?}");
        assert!(!capabilities.native_url_open, "{os:?}");
        assert_eq!(capabilities.terminal, TerminalSupport::Unsupported, "{os:?}");
    }
}

#[test]
fn an_unrecognised_platform_is_offered_nothing_it_might_not_have() {
    let other = Capabilities::for_target(Target::Native(OperatingSystem::Other));
    assert!(!other.os_sandbox);
    assert!(!other.url_open);
    assert_eq!(other.terminal, TerminalSupport::Unsupported);
}

#[test]
fn a_sandboxed_build_gets_none_of_the_platform_underneath_it() {
    for os in [OperatingSystem::Wasi, OperatingSystem::Other, OperatingSystem::Linux] {
        let capabilities = Capabilities::for_target(Target::Wasm(os));
        assert!(!capabilities.os_sandbox, "{os:?}");
        assert!(!capabilities.background_processes, "{os:?}");
        assert!(!capabilities.url_open, "{os:?}");
        assert!(!capabilities.native_url_open, "{os:?}");
    }
}

#[test]
fn the_most_restrictive_profile_is_what_a_bare_wasm_build_resolves_to() {
    assert_eq!(
        Capabilities::SANDBOXED,
        Capabilities::for_target(Target::Wasm(OperatingSystem::Other))
    );
}

#[test]
fn every_platform_has_something_to_call_itself() {
    for os in [
        OperatingSystem::MacOs,
        OperatingSystem::Linux,
        OperatingSystem::Windows,
        OperatingSystem::Wasi,
        OperatingSystem::Other,
    ] {
        assert!(!os.name().is_empty(), "{os:?}");
    }
}

#[cfg(feature = "memory")]
#[test]
fn a_host_asked_for_nothing_extra_still_answers_every_optional_call() {
    let host = memory::memory_host(memory::MemoryFileSystem::new());

    assert!(
        futures_executor::block_on(host.clipboard().copy("trogonai")).is_err(),
        "a host given no clipboard has none"
    );
    host.terminal_title().clear();
    assert_eq!(
        host.operating_system_text(),
        Target::current().operating_system().name()
    );
}

#[cfg(feature = "memory")]
#[test]
fn a_host_that_asked_the_platform_reports_what_it_found_rather_than_the_tag() {
    let host = Host::builder(
        Capabilities::SANDBOXED,
        Arc::new(memory::FixedClock::new()),
        Arc::new(memory::MemoryFileSystem::new()),
        Arc::new(memory::OfflineTransport),
        Arc::new(NoSecretStore),
        Arc::new(NoUrlOpener),
    )
    .with_operating_system_text("Darwin 25.6.0")
    .build();

    assert_eq!(host.operating_system_text(), "Darwin 25.6.0");
}

#[test]
fn a_sandbox_still_knows_which_platform_is_underneath_it() {
    assert_eq!(
        Target::Wasm(OperatingSystem::Wasi).operating_system(),
        OperatingSystem::Wasi
    );
}
