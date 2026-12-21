use std::time::Duration;

/// How many events of a running child may wait to be read before the thread
/// that produces them waits for the reader.
pub(crate) const EVENT_BACKLOG: usize = 1024;

/// How many requests to a component's thread may wait before a further one is
/// refused.
pub(crate) const REQUEST_BACKLOG: usize = 1024;

/// How long a producer that found the queue full waits before it looks again.
pub(crate) const FULL_QUEUE_RETRY: Duration = Duration::from_millis(1);
