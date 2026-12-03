use std::collections::BTreeMap;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use super::super::{ReadError, validation::present};

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum EventWire {
    Message {
        #[serde(flatten)]
        location: LocationWire,
        message: String,
        #[serde(rename = "isRoot")]
        is_root: bool,
        text: String,
        #[serde(deserialize_with = "nullable")]
        context: Option<String>,
        author: AuthorWire,
        #[serde(default)]
        files: Vec<FileWire>,
        #[serde(default)]
        links: Vec<LinkWire>,
        #[serde(default)]
        mentioned: Vec<AuthorWire>,
    },
    Edited {
        #[serde(flatten)]
        location: LocationWire,
        message: String,
        text: String,
        author: AuthorWire,
        #[serde(default)]
        links: Vec<LinkWire>,
        #[serde(rename = "linksOnly", default, deserialize_with = "present")]
        links_only: Option<bool>,
        #[serde(default)]
        mentioned: Vec<AuthorWire>,
    },
    Deleted {
        #[serde(flatten)]
        location: LocationWire,
        message: String,
    },
    Reaction {
        #[serde(flatten)]
        location: LocationWire,
        message: String,
        emoji: String,
        added: bool,
        author: AuthorWire,
    },
    Lifecycle {
        channel: String,
        thread: String,
        #[serde(rename = "type")]
        event_type: String,
        title: String,
        #[serde(deserialize_with = "nullable")]
        url: Option<String>,
        body: Option<String>,
        labels: BTreeMap<String, String>,
        unset: Vec<String>,
        #[serde(default, deserialize_with = "present")]
        owns: Option<Vec<String>>,
        #[serde(deserialize_with = "nullable")]
        reply: Option<String>,
        #[serde(rename = "createRoot")]
        create_root: bool,
        #[serde(default, deserialize_with = "present")]
        retitled: Option<bool>,
        author: AuthorWire,
    },
}

#[derive(Deserialize, Serialize)]
struct LocationWire {
    channel: String,
    thread: String,
    #[serde(deserialize_with = "nullable")]
    subthread: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct AuthorWire {
    id: String,
    handle: String,
    name: String,
    #[serde(deserialize_with = "nullable")]
    avatar: Option<String>,
    is_bot: bool,
}

impl AuthorWire {
    fn valid(&self) -> bool {
        !self.id.is_empty() && !self.handle.is_empty() && !self.name.is_empty()
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum MediaWire {
    Image,
    File,
    Video,
    Audio,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct FileWire {
    #[serde(rename = "type")]
    media: MediaWire,
    #[serde(default, deserialize_with = "present")]
    name: Option<String>,
    #[serde(default, deserialize_with = "present")]
    mime_type: Option<String>,
    #[serde(default, deserialize_with = "present")]
    size: Option<u64>,
    #[serde(default, deserialize_with = "present")]
    url: Option<String>,
    #[serde(default, deserialize_with = "present")]
    fetch_metadata: Option<BTreeMap<String, String>>,
}

impl FileWire {
    fn valid(&self) -> bool {
        self.name.as_deref().is_none_or(|name| bounded(name, 0, 1_000))
            && self.mime_type.as_deref().is_none_or(|mime| bounded(mime, 0, 255))
            && self.url.as_deref().is_none_or(|url| bounded(url, 0, 4_000))
            && self
                .fetch_metadata
                .as_ref()
                .is_none_or(|fields| fields.values().all(|value| bounded(value, 0, 4_000)))
    }
}

#[derive(Deserialize, Serialize)]
struct LinkWire {
    url: String,
    thread: String,
    message: String,
    #[serde(deserialize_with = "nullable")]
    snapshot: Option<SnapshotWire>,
}

impl LinkWire {
    fn valid(&self) -> bool {
        bounded(&self.url, 1, 4_000)
            && bounded(&self.thread, 3, 300)
            && bounded(&self.message, 1, 300)
            && self.snapshot.as_ref().is_none_or(SnapshotWire::valid)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SnapshotWire {
    author: String,
    text: String,
    #[serde(deserialize_with = "nullable")]
    created_at: Option<String>,
    files: Vec<SnapshotFileWire>,
}

impl SnapshotWire {
    fn valid(&self) -> bool {
        bounded(&self.author, 1, 256)
            && bounded(&self.text, 0, 10_000)
            && self.created_at.as_deref().is_none_or(|date| bounded(date, 0, 64))
            && self.files.len() <= 20
            && self.files.iter().all(|file| {
                bounded(&file.name, 1, 1_000) && file.url.as_deref().is_none_or(|url| bounded(url, 0, 4_000))
            })
    }
}

#[derive(Deserialize, Serialize)]
struct SnapshotFileWire {
    name: String,
    #[serde(deserialize_with = "nullable")]
    url: Option<String>,
}

fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de>>(deserializer: D) -> Result<Option<T>, D::Error> {
    Option::deserialize(deserializer)
}

pub(super) fn bounded(value: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&value.encode_utf16().count())
}

fn target(value: &str, key: &str) -> bool {
    bounded(value, 3, 300) && value.strip_prefix(key).is_some_and(|suffix| suffix.starts_with(':'))
}

pub(super) fn location(value: &Value, key: &str) -> Result<(String, String), ReadError> {
    let event: EventWire = serde_json::from_value(value.clone()).map_err(|_| ReadError::INVALID_QUERY)?;
    let (channel, thread, subthread) = match &event {
        EventWire::Message { location, .. }
        | EventWire::Edited { location, .. }
        | EventWire::Deleted { location, .. }
        | EventWire::Reaction { location, .. } => (&location.channel, &location.thread, location.subthread.as_deref()),
        EventWire::Lifecycle { channel, thread, .. } => (channel, thread, None),
    };
    let valid = match &event {
        EventWire::Message {
            author,
            files,
            links,
            mentioned,
            ..
        } => {
            author.valid()
                && files.len() <= 20
                && files.iter().all(FileWire::valid)
                && valid_links(links)
                && valid_mentions(mentioned)
        }
        EventWire::Edited {
            author,
            links,
            mentioned,
            ..
        } => author.valid() && valid_links(links) && valid_mentions(mentioned),
        EventWire::Deleted { .. } => true,
        EventWire::Reaction { author, .. } | EventWire::Lifecycle { author, .. } => author.valid(),
    };
    if !valid || !target(channel, key) || !target(thread, key) || subthread.is_some_and(|id| !target(id, key)) {
        return Err(ReadError::INVALID_QUERY);
    }
    Ok((channel.clone(), thread.clone()))
}

fn valid_links(links: &[LinkWire]) -> bool {
    links.len() <= 10 && links.iter().all(LinkWire::valid)
}

fn valid_mentions(mentioned: &[AuthorWire]) -> bool {
    mentioned.len() <= 50 && mentioned.iter().all(AuthorWire::valid)
}
