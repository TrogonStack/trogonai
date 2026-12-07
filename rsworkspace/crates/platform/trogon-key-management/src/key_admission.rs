/// The registration owner's authoritative platform-side admission control.
/// A pause is not the provider-side veto and never triggers a provider call
/// (ADR#0030 Decision 6).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyAdmission {
    Enabled,
    Paused,
}
