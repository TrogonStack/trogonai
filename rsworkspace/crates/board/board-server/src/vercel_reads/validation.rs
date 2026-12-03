use board_domain::thread::Labels;
use serde::{Deserialize, Deserializer};

pub(super) fn validates_channel(channel: &str) -> bool {
    channel.len() <= 2048 && channel.split('/').all(|segment| ascii_name(segment, b"_-"))
}

fn ascii_name(value: &str, punctuation: &[u8]) -> bool {
    let alphanumeric = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    value.bytes().next().is_some_and(alphanumeric) && value.bytes().all(|b| alphanumeric(b) || punctuation.contains(&b))
}

pub(super) fn validates_labels(labels: &Labels) -> bool {
    labels.iter().all(|(key, value)| {
        valid_label_key(key) && value.encode_utf16().count() <= 256 && !value.chars().any(char::is_control)
    })
}

pub(super) fn valid_label_key(key: &str) -> bool {
    key.len() <= 64 && ascii_name(key, b"_.-") && !matches!(key, "constructor" | "prototype")
}

pub(super) fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(de: D) -> Result<Option<T>, D::Error> {
    T::deserialize(de).map(Some)
}
