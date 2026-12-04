use super::reply_subject::{ReplySubject, ReplySubjectError};

pub(super) struct MessageHeader {
    pub subject: String,
    pub reply: Option<ReplySubject>,
    pub payload_size: usize,
}

#[derive(Debug, thiserror::Error)]
pub(super) enum HeaderError {
    #[error("unexpected NATS probe message field count")]
    FieldCount,
    #[error("invalid NATS probe message subject")]
    Subject,
    #[error("unexpected NATS probe subscription identifier")]
    Subscription,
    #[error(transparent)]
    Reply(#[from] ReplySubjectError),
    #[error("invalid NATS probe message size")]
    Size,
    #[error("NATS probe message size exceeds the machine range")]
    SizeOverflow(#[source] std::num::ParseIntError),
    #[error("oversized NATS probe message")]
    TooLarge,
}

pub(super) fn parse(header: &str) -> Result<MessageHeader, HeaderError> {
    let fields: Vec<_> = header.split(' ').collect();
    let (subject, subscription, reply, size) = match fields.as_slice() {
        [subject, subscription, size] => (*subject, *subscription, None, *size),
        [subject, subscription, reply, size] => (*subject, *subscription, Some(ReplySubject::parse(reply)?), *size),
        _ => return Err(HeaderError::FieldCount),
    };
    if !subject
        .bytes()
        .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'*' | b'>'))
        || subject.split('.').any(str::is_empty)
    {
        return Err(HeaderError::Subject);
    }
    if subscription != "1" {
        return Err(HeaderError::Subscription);
    }
    if size.is_empty() || !size.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(HeaderError::Size);
    }
    let payload_size = size.parse().map_err(HeaderError::SizeOverflow)?;
    if payload_size > 4096 {
        return Err(HeaderError::TooLarge);
    }
    Ok(MessageHeader {
        subject: subject.to_owned(),
        reply,
        payload_size,
    })
}
