use std::sync::Arc;

use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{Mode, PrivateStore};

use super::*;

#[test]
fn platform_secret_store_names_the_os_backend() {
    let home = PrivateStore::new(MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR));
    let store = platform_secret_store(
        home,
        Arc::new(NativeProcessSpawn::new()),
        Arc::new(ProcessEnvironment),
        trogonai_harness_host::Tracer::disabled(),
    );
    #[cfg(target_os = "macos")]
    assert_eq!(store.backend_label(), "macOS Keychain");
    #[cfg(not(target_os = "macos"))]
    assert_eq!(store.backend_label(), "profile file");
}
#[test]
fn alternate_profiles_do_not_use_the_default_keychain_identity() {
    let selected = trogonai_harness_types::Profile::at("/profiles/chosen");
    let home = PrivateStore::new(MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR))
        .with_profile(&selected)
        .unwrap();
    let store = platform_secret_store(
        home,
        Arc::new(NativeProcessSpawn::new()),
        Arc::new(trogonai_harness_host::MapEnvironment::new().with("HOME", "/home/ada")),
        trogonai_harness_host::Tracer::disabled(),
    );
    assert_eq!(store.backend_label(), "profile file");
}
