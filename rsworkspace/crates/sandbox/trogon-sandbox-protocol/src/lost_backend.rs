/// What a worker knows about the backend resource of a lease it lost.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum LostBackend {
    /// The worker saw the resource destroyed or confirmed it absent, so a release has nothing left to tear down.
    Gone,
    /// The worker can no longer vouch for the resource; a release still tears it down.
    Unknown,
}
