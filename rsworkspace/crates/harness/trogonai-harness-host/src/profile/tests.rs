use super::{Capability, RuntimeProfile};

#[test]
fn a_build_that_declares_no_profile_is_a_native_one() {
    assert_eq!(RuntimeProfile::default(), RuntimeProfile::NATIVE);
    assert!(RuntimeProfile::default().allows(Capability::DurableSessions));
    assert!(!RuntimeProfile::default().allows(Capability::JsHostSessions));
}

#[test]
fn a_capability_is_asked_for_one_at_a_time() {
    assert!(!RuntimeProfile::WASM.allows(Capability::DurableSessions));
    assert!(RuntimeProfile::WASM.allows(Capability::JsHostClipboard));
    assert!(RuntimeProfile::WASM.allows(Capability::JsHostConfig));
    assert!(RuntimeProfile::WASM.allows(Capability::JsHostSessions));
}

/// Where a thing is done is a choice, and each profile makes it once.
#[test]
fn no_capability_is_both_the_builds_own_and_the_hosts() {
    let pairs = [
        (Capability::Clipboard, Capability::JsHostClipboard),
        (Capability::NativeAuth, Capability::JsHostAuth),
        (Capability::UrlOpening, Capability::JsHostUrlOpen),
        (Capability::DurableSessions, Capability::JsHostSessions),
    ];
    for (own, delegated) in pairs {
        assert!(RuntimeProfile::NATIVE.allows(own));
        assert!(!RuntimeProfile::NATIVE.allows(delegated));
        assert!(!RuntimeProfile::WASM.allows(own));
        assert!(RuntimeProfile::WASM.allows(delegated));
    }
}

#[test]
fn a_hosted_workspace_does_not_bring_the_tools_that_read_one_directly() {
    assert!(RuntimeProfile::WASM.allows(Capability::JsHostWorkspace));
    assert!(!RuntimeProfile::WASM.allows(Capability::Tools));
    assert!(!RuntimeProfile::NATIVE.allows(Capability::JsHostWorkspace));
}

#[test]
fn the_two_profiles_share_no_capability() {
    for capability in Capability::ALL {
        assert!(
            !(RuntimeProfile::NATIVE.allows(capability) && RuntimeProfile::WASM.allows(capability)),
            "{capability:?} is enabled in both profiles"
        );
        assert!(!RuntimeProfile::NONE.allows(capability));
    }
}

#[test]
fn a_capability_taken_away_is_no_longer_allowed() {
    let restricted = RuntimeProfile::NATIVE.without(&[Capability::AutoUpgrade]);
    assert!(!restricted.allows(Capability::AutoUpgrade));
    assert!(restricted.allows(Capability::Tools));
}
