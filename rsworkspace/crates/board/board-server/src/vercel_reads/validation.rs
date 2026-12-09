use board_domain::thread::Labels;
use serde::{Deserialize, Deserializer, de::Error as _};
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(untagged)]
enum LabelsRepr {
    Map(BTreeMap<String, String>),
    Entries { entries: Vec<LabelRepr> },
}

#[derive(Deserialize)]
struct LabelRepr {
    key: String,
    value: String,
}

impl From<LabelsRepr> for Labels {
    fn from(value: LabelsRepr) -> Self {
        match value {
            LabelsRepr::Map(labels) => labels.into_iter().collect(),
            LabelsRepr::Entries { entries } => entries.into_iter().map(|entry| (entry.key, entry.value)).collect(),
        }
    }
}

pub(super) fn labels<'de, D: Deserializer<'de>>(de: D) -> Result<Labels, D::Error> {
    LabelsRepr::deserialize(de).map(Labels::from).map_err(D::Error::custom)
}

pub(super) fn optional_labels<'de, D: Deserializer<'de>>(de: D) -> Result<Option<Labels>, D::Error> {
    Option::<LabelsRepr>::deserialize(de)
        .map(|labels| labels.map(Labels::from))
        .map_err(D::Error::custom)
}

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
