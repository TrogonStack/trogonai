/// Most replies one Board thread may hold waiting for import.
pub const MAX_PENDING_PER_THREAD: usize = 32;
/// Most encoded bytes one Board thread's waiting replies may hold.
pub const MAX_THREAD_QUEUE_BYTES: usize = 128 * 1024;
/// Stream id prefix of a Board thread's inbound Slack reply queue.
pub const SLACK_INBOUND_STREAM_PREFIX: &str = "slack_inbound";
