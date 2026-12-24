//! What a bridge does to its platform, one trait per operation. The pipeline
//! and a reply shown as it is written both send through these, so they live
//! apart from either.

use std::time::Duration;

/// Show the typing indicator to a reply target. One trait per outbound
/// operation; never carries agent concepts.
#[allow(async_fn_in_trait)]
pub trait SendTyping<T> {
    type Error: std::error::Error + 'static;
    type Output;

    async fn typing(&self, to: T) -> Result<Self::Output, Self::Error>;
}

/// Send text to a reply target. One trait per outbound operation; never
/// carries agent concepts.
#[allow(async_fn_in_trait)]
pub trait SendText<T> {
    type Error: std::error::Error + 'static;
    type Message;

    async fn send_text(&self, to: T, text: &str) -> Result<Self::Message, Self::Error>;

    /// Split a reply into messages the platform accepts. Each platform measures
    /// its size limit its own way, so the split belongs to the sender.
    fn chunks<'t>(&self, text: &'t str) -> Vec<&'t str>;
}

/// Replace the text of a message this bridge sent, which is how a reply is
/// shown as the agent writes it. One trait per outbound operation; never
/// carries agent concepts.
#[allow(async_fn_in_trait)]
pub trait EditText<T>: SendText<T> {
    type Edited;

    async fn edit_text(&self, to: T, sent: &Self::Message, text: &str) -> Result<Self::Edited, Self::Error>;

    /// How often a reply being written may be edited. Platforms rate-limit
    /// edits per chat, and a reply that outruns the limit is throttled or
    /// refused, so the platform's sender says how fast it can go. Zero means
    /// never: every reply is sent whole when its turn ends.
    fn edit_interval(&self) -> Duration;
}
