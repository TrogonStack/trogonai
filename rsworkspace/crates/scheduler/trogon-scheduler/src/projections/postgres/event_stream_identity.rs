use async_nats::jetstream::stream;

/// Tells one incarnation of the event stream from another by its creation time.
///
/// A recreated stream restarts its sequences, so a checkpoint taken from the
/// previous one can be ahead of, equal to or behind the new tail without
/// describing any of its events.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct EventStreamIdentity(i64);

impl EventStreamIdentity {
    pub(super) const fn from_nanos(nanos: i64) -> Self {
        Self(nanos)
    }

    pub(super) const fn as_nanos(self) -> i64 {
        self.0
    }
}

impl From<&stream::Info> for EventStreamIdentity {
    fn from(info: &stream::Info) -> Self {
        let nanos = info.created.unix_timestamp_nanos();
        Self(nanos.clamp(i64::MIN.into(), i64::MAX.into()) as i64)
    }
}
