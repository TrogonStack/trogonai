/// Associates a decider state with the payload persisted in a snapshot.
///
/// Restore through [`TryFrom`] so that state satisfies the same invariants as
/// replay from the beginning, even when there are no events after the snapshot.
/// States whose payload is already valid can use the infallible conversion
/// supplied by [`From`]. [`AsRef`] borrows the payload for persistence.
pub trait StateSnapshot: TryFrom<Self::Payload> + AsRef<Self::Payload> {
    /// Value encoded in and decoded from a snapshot.
    type Payload;
}

/// The concrete reason a decoded snapshot could not become valid state.
pub type SnapshotRestoreError<S> = <S as TryFrom<<S as StateSnapshot>::Payload>>::Error;
