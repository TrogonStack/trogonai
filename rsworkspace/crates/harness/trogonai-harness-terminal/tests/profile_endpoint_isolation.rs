#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![cfg(unix)]

//! Distinct profile authorities must not share a fallback transport.

use std::path::PathBuf;
use trogonai_harness_host::OperatingSystem;
use trogonai_harness_terminal::host::{resolve_endpoint_selection, resolve_profile_endpoint_selection};
use trogonai_harness_types::Profile;

fn long_root() -> PathBuf {
    PathBuf::from("/profiles").join("a".repeat(120)).join("chosen")
}

#[test]
fn a_custom_profile_and_its_dot_trogonai_child_have_separate_fallback_endpoints() {
    let root = long_root();
    let parent = resolve_profile_endpoint_selection(OperatingSystem::MacOs, &Profile::at(root.clone()), 7).unwrap();
    let child =
        resolve_profile_endpoint_selection(OperatingSystem::MacOs, &Profile::at(root.join(".trogonai-agent")), 7)
            .unwrap();
    assert!(parent.uses_fallback && child.uses_fallback);
    assert_ne!(parent.authority_root, child.authority_root);
    assert_ne!(parent.transport_root, child.transport_root);
    assert_ne!(parent.endpoint_path, child.endpoint_path);
}

#[test]
fn default_home_fallback_keeps_its_pinned_transport_identity() {
    let selected = resolve_endpoint_selection(OperatingSystem::MacOs, &long_root(), 7).unwrap();
    assert!(selected.uses_fallback);
    assert_eq!(
        selected.endpoint_path,
        PathBuf::from("/private/tmp/trogonai-terminal-7-59f17203d31920b6d308466b86294394/host.sock")
    );
}
