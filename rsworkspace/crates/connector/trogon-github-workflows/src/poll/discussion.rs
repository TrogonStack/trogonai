use std::collections::BTreeSet;
use std::num::NonZeroU64;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::{Config, Cursor, Reader};
use crate::Transport;

#[derive(Clone, Copy, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub(super) enum Kind {
    Comment,
    Review,
    Inline,
}

#[derive(Deserialize, Serialize)]
struct Author {
    login: String,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all(serialize = "camelCase"))]
struct Item {
    id: NonZeroU64,
    #[serde(rename(deserialize = "user"))]
    author: Option<Author>,
    body: Option<String>,
    #[serde(rename(deserialize = "html_url"))]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    submitted_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    original_line: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    in_reply_to_id: Option<NonZeroU64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Inline {
    #[serde(flatten)]
    comment: Item,
    thread_id: Option<String>,
}

#[derive(Default, Serialize)]
struct Backlog {
    remaining: usize,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Discussion {
    new_comments: Vec<Item>,
    new_reviews: Vec<Item>,
    inline_comments: Vec<Inline>,
    excluded_comments: Vec<Item>,
    excluded_reviews: Vec<Item>,
    excluded_inline_comments: Vec<Inline>,
    inline_comments_fetch: &'static str,
    backlog: Backlog,
}

impl Discussion {
    pub fn changed(&self) -> bool {
        !self.new_comments.is_empty() || !self.new_reviews.is_empty() || !self.inline_comments.is_empty()
    }

    pub fn read(
        reader: &Reader<impl Transport>,
        config: &Config,
        cursor: &mut Cursor,
        terminal: bool,
        already_awake: bool,
    ) -> Result<Self> {
        let number = cursor.number;
        let mut unseen = Vec::new();
        let mut ids = BTreeSet::new();
        for (kind, path) in [
            (Kind::Comment, format!("issues/{number}/comments")),
            (Kind::Review, format!("pulls/{number}/reviews")),
            (Kind::Inline, format!("pulls/{number}/comments")),
        ] {
            for item in reader.pages::<Item>(&path, None)? {
                let key = (kind, item.id);
                if item.state.as_deref() == Some("PENDING") || cursor.delivered.contains(&key) || !ids.insert(key) {
                    continue;
                }
                let timestamp = match kind {
                    Kind::Review => &item.submitted_at,
                    _ => &item.created_at,
                }
                .as_ref()
                .context("missing GitHub activity time")?;
                unseen.push((timestamp.clone(), kind, item));
            }
        }
        unseen.sort_by(|(left, k, a), (right, other, b)| (left, k, a.id).cmp(&(right, other, b.id)));
        let mut ignored = config.ignore_authors.clone();
        if !config.include_own_activity && !unseen.is_empty() {
            let viewer = reader.get("user")?;
            ignored.push(viewer["login"].as_str().context("missing GitHub login")?.to_owned());
        }
        let mut result = Self {
            inline_comments_fetch: "ok",
            ..Self::default()
        };
        let mut delivered = 0;
        for (_, kind, item) in unseen {
            let excluded = item
                .author
                .as_ref()
                .is_some_and(|author| ignored.iter().any(|login| login.eq_ignore_ascii_case(&author.login)));
            if !excluded {
                if !terminal && delivered >= 10 {
                    ids.remove(&(kind, item.id));
                    result.backlog.remaining += 1;
                    continue;
                }
                delivered += 1;
            }
            match (kind, excluded) {
                (Kind::Comment, false) => result.new_comments.push(item),
                (Kind::Comment, true) => result.excluded_comments.push(item),
                (Kind::Review, false) => result.new_reviews.push(item),
                (Kind::Review, true) => result.excluded_reviews.push(item),
                (Kind::Inline, excluded) => {
                    let comments = if excluded {
                        &mut result.excluded_inline_comments
                    } else {
                        &mut result.inline_comments
                    };
                    comments.push(Inline {
                        comment: item,
                        thread_id: None,
                    });
                }
            }
        }
        if already_awake || result.changed() {
            cursor.delivered.extend(ids);
        }
        Ok(result)
    }
}
