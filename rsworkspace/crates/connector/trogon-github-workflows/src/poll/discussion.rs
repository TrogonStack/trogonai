use std::collections::BTreeSet;
use std::num::NonZeroU64;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::{Backlog, Config, Cursor, Key, Reader};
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
#[serde(rename_all = "camelCase")]
pub(super) struct Discussion {
    new_comments: Vec<Item>,
    new_reviews: Vec<Item>,
    inline_comments: Vec<Inline>,
    excluded_comments: Vec<Item>,
    excluded_reviews: Vec<Item>,
    excluded_inline_comments: Vec<Inline>,
    inline_comments_fetch: &'static str,
}

impl Discussion {
    pub fn empty() -> Self {
        Self {
            inline_comments_fetch: "ok",
            ..Self::default()
        }
    }

    pub fn changed(&self) -> bool {
        !self.new_comments.is_empty() || !self.new_reviews.is_empty() || !self.inline_comments.is_empty()
    }

    pub fn read(
        reader: &Reader<impl Transport>,
        config: &Config,
        cursor: &mut Cursor,
        seen: &impl Fn(&str) -> Result<bool>,
        terminal: bool,
        already_awake: bool,
        backlog: &mut Backlog,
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
                if item.state.as_deref() == Some("PENDING")
                    || cursor.delivered.contains(&key)
                    || !ids.insert(key)
                    || seen(&Key::Item(kind, item.id).encode()?)?
                {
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
        // Ignored context must never crowd out the item that wakes an open watch.
        let (excluded, active): (Vec<_>, Vec<_>) = unseen.into_iter().partition(|(_, _, item)| {
            item.author
                .as_ref()
                .is_some_and(|author| ignored.iter().any(|login| login.eq_ignore_ascii_case(&author.login)))
        });
        let mut result = Self::empty();
        let mut delivered = Vec::new();
        for (items, excluded) in [(active, false), (excluded, true)] {
            let mut items = items.into_iter();
            while let Some((_, kind, item)) = items.next() {
                if !terminal && !excluded && delivered.len() >= 10 {
                    backlog.remaining += items.len() + 1;
                    break;
                }
                let key = (kind, item.id);
                let accepted = match (kind, excluded) {
                    (Kind::Comment, false) => backlog.push(&mut result.new_comments, item)?,
                    (Kind::Comment, true) => backlog.push(&mut result.excluded_comments, item)?,
                    (Kind::Review, false) => backlog.push(&mut result.new_reviews, item)?,
                    (Kind::Review, true) => backlog.push(&mut result.excluded_reviews, item)?,
                    (Kind::Inline, excluded) => {
                        let comments = if excluded {
                            &mut result.excluded_inline_comments
                        } else {
                            &mut result.inline_comments
                        };
                        backlog.push(
                            comments,
                            Inline {
                                comment: item,
                                thread_id: None,
                            },
                        )?
                    }
                };
                if !accepted {
                    backlog.remaining += items.len();
                    break;
                }
                delivered.push(key);
            }
        }
        if already_awake || result.changed() {
            cursor.delivered.extend(delivered);
        }
        Ok(result)
    }
}
