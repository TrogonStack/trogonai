/// Reads a JetStream message's stream sequence from its `$JS.ACK` reply subject.
///
/// Accepts both ADR-15 layouts, as `async_nats::jetstream::Message::info` does:
/// `$JS.ACK.<stream>.<consumer>.<delivered>.<stream_seq>.<consumer_seq>.<timestamp>.<pending>`,
/// and the longer one that adds the domain and account hash before the stream.
/// `None` for anything else, such as a message delivered without a reply.
pub fn stream_sequence(message: &async_nats::Message) -> Option<u64> {
    ack_token(message, 1)
}

/// Reads how many times the consumer has delivered this message, counting
/// this delivery, from its `$JS.ACK` reply subject, in either layout
/// [`stream_sequence`] accepts. The first delivery is 1; a redelivery after
/// `ack_wait` or a nak counts too. Same value as
/// `async_nats::jetstream::Message::info().delivered`, for code that holds
/// only the inner `async_nats::Message`.
pub fn delivery_count(message: &async_nats::Message) -> Option<u64> {
    ack_token(message, 0)
}

/// Reads a JetStream message's consumer sequence from its `$JS.ACK` reply
/// subject, in either layout [`stream_sequence`] accepts. A consumer numbers
/// what it delivers 1, 2, 3, … with no gaps, so a reader that sees one skipped
/// lost a delivery on the way.
pub fn consumer_sequence(message: &async_nats::Message) -> Option<u64> {
    ack_token(message, 2)
}

/// The number `offset` tokens after the delivery count in the reply subject.
fn ack_token(message: &async_nats::Message, offset: usize) -> Option<u64> {
    let tokens = message.reply.as_deref()?.strip_prefix("$JS.ACK.")?;
    let index = match tokens.matches('.').count() + 1 {
        7 => 2,
        n if n >= 9 => 4,
        _ => return None,
    };
    tokens.split('.').nth(index + offset)?.parse().ok()
}

#[cfg(test)]
mod tests;
