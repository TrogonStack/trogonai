/// The platform-owned lifecycle of one key backend registration (ADR#0030).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyBackendLifecycle {
    PendingValidation,
    Active,
    Retired,
}
