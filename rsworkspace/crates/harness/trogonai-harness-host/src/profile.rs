//! Which parts of the runtime a given host is allowed to run at all.

/// One thing a build may or may not be allowed to do.
///
/// Every capability is either something the build does for itself or something
/// it delegates to a JavaScript host, and the two sets are disjoint in both
/// profiles: a build that asks the page for its sessions is a build that must
/// not also open a session file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Capability {
    /// The agent yields between steps instead of driving its own loop.
    CooperativeAgent,
    /// Sessions survive the process.
    DurableSessions,
    /// Usage is accumulated against a stored profile.
    ProfileUsage,
    /// Credentials are held by the platform's own secret store.
    NativeAuth,
    /// The workspace is indexed for search.
    FileIndex,
    /// MCP servers may be connected.
    Mcp,
    /// Turns may be delegated to subagents.
    Subagents,
    /// The binary may replace itself.
    AutoUpgrade,
    /// Skills may be discovered and invoked.
    Skills,
    /// The system clipboard is reachable.
    Clipboard,
    /// URLs may be opened.
    UrlOpening,
    /// Web search is available.
    WebSearch,
    /// The built-in tools are registered.
    Tools,
    /// Clipboard access comes from the JavaScript host.
    JsHostClipboard,
    /// Configuration comes from the JavaScript host.
    JsHostConfig,
    /// Prompt history comes from the JavaScript host.
    JsHostPromptHistory,
    /// Sessions come from the JavaScript host.
    JsHostSessions,
    /// Credentials come from the JavaScript host.
    JsHostAuth,
    /// URLs are opened by the JavaScript host.
    JsHostUrlOpen,
    /// The workspace is served by the JavaScript host.
    JsHostWorkspace,
}

impl Capability {
    /// All supported values in stable enumeration order.
    pub const ALL: [Self; 20] = [
        Self::CooperativeAgent,
        Self::DurableSessions,
        Self::ProfileUsage,
        Self::NativeAuth,
        Self::FileIndex,
        Self::Mcp,
        Self::Subagents,
        Self::AutoUpgrade,
        Self::Skills,
        Self::Clipboard,
        Self::UrlOpening,
        Self::WebSearch,
        Self::Tools,
        Self::JsHostClipboard,
        Self::JsHostConfig,
        Self::JsHostPromptHistory,
        Self::JsHostSessions,
        Self::JsHostAuth,
        Self::JsHostUrlOpen,
        Self::JsHostWorkspace,
    ];

    const fn bit(self) -> u32 {
        1 << (self as u32)
    }
}

/// What a build is allowed to do, as a set of capabilities.
///
/// A set rather than a struct of flags, because every reader asks the same
/// question of one capability at a time and no reader wants all twenty. It also
/// makes the two profiles below readable as what they enable rather than as
/// forty lines of `true` and `false`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeProfile {
    enabled: u32,
}

impl RuntimeProfile {
    /// A profile allowing nothing, to build one up from.
    pub const NONE: Self = Self { enabled: 0 };

    /// What a native build does.
    pub const NATIVE: Self = Self::NONE.with(&[
        Capability::DurableSessions,
        Capability::ProfileUsage,
        Capability::NativeAuth,
        Capability::FileIndex,
        Capability::Mcp,
        Capability::Subagents,
        Capability::AutoUpgrade,
        Capability::Skills,
        Capability::Clipboard,
        Capability::UrlOpening,
        Capability::WebSearch,
        Capability::Tools,
    ]);

    /// What a WebAssembly build does.
    ///
    /// It drives no loop of its own and owns nothing that outlives the page, so
    /// everything it still does, it does by asking the host.
    pub const WASM: Self = Self::NONE.with(&[
        Capability::CooperativeAgent,
        Capability::JsHostClipboard,
        Capability::JsHostConfig,
        Capability::JsHostPromptHistory,
        Capability::JsHostSessions,
        Capability::JsHostAuth,
        Capability::JsHostUrlOpen,
        Capability::JsHostWorkspace,
    ]);

    /// The same profile with these capabilities added.
    #[must_use]
    pub const fn with(self, capabilities: &[Capability]) -> Self {
        let mut enabled = self.enabled;
        let mut index = 0;
        while index < capabilities.len() {
            enabled |= capabilities[index].bit();
            index += 1;
        }
        Self { enabled }
    }

    /// The same profile with these capabilities removed.
    #[must_use]
    pub const fn without(self, capabilities: &[Capability]) -> Self {
        let mut enabled = self.enabled;
        let mut index = 0;
        while index < capabilities.len() {
            enabled &= !capabilities[index].bit();
            index += 1;
        }
        Self { enabled }
    }

    /// Whether this build may do that.
    #[must_use]
    pub const fn allows(self, capability: Capability) -> bool {
        self.enabled & capability.bit() != 0
    }
}

impl Default for RuntimeProfile {
    fn default() -> Self {
        Self::NATIVE
    }
}

#[cfg(test)]
mod tests {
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
}
