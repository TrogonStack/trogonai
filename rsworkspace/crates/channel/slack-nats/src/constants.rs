/// Name of the single JetStream stream that carries all Slack traffic.
pub const STREAM_NAME: &str = "SLACK";

/// Subjects covered by the stream.
///
/// Uses `slack.>` so that both raw events from `trogon-source-slack`
/// (`slack.event.*`, `slack.interaction.*`, `slack.command.*`) and enriched
/// events (`slack.inbound.*`, `slack.outbound.*`) land in the same stream.
/// Consumers filter by specific subject prefixes.
pub const STREAM_SUBJECTS: &[&str] = &["slack.>"];
