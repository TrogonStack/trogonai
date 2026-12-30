use std::collections::BTreeSet;

use trogon_team::{ChannelPrincipal, MessageId};
use trogonai_proto::teams::{ChannelPost, ReadChannelResponse};

/// Check an unread response against the request before displaying any post.
///
/// Another client can advance the durable cursor between pages. Neither
/// that cursor nor the exclusive continuation may be crossed backwards.
pub fn valid_channel_page(page: &ReadChannelResponse, limit: u32, after_revision: Option<u64>) -> bool {
    let (Some(revision), Some(joined), Some(archived)) = (page.revision, page.joined, page.archived) else {
        return false;
    };
    if revision == 0
        || !(1..=128).contains(&limit)
        || page.posts.len() > limit as usize
        || after_revision.is_some_and(|after| after == 0 || after > revision)
        || (archived && page.post_capacity.is_some())
    {
        return false;
    }
    if !joined {
        return page.cursor.is_none() && page.posts.is_empty() && page.post_capacity.is_none();
    }
    let Some(cursor) = page.cursor.filter(|n| (1..=revision).contains(n)) else {
        return false;
    };
    let mut previous = cursor.max(after_revision.unwrap_or_default());
    let mut seen = BTreeSet::new();
    for post in &page.posts {
        let (Some(position), Some(id)) = (post.revision, post.message_id.as_deref()) else {
            return false;
        };
        if position <= previous || position > revision || !seen.insert(id) || !valid_post(post, id) {
            return false;
        }
        previous = position;
    }
    true
}

fn valid_post(post: &ChannelPost, id: &str) -> bool {
    let mut mentions = BTreeSet::new();
    MessageId::new(id).is_ok()
        && post
            .sender
            .as_deref()
            .is_some_and(|sender| ChannelPrincipal::new(sender).is_ok())
        && post
            .text
            .as_deref()
            .is_some_and(|text| text.len() <= 2048 && !text.trim().is_empty())
        && post
            .reply_to
            .as_deref()
            .is_none_or(|parent| parent != id && MessageId::new(parent).is_ok())
        && post.mentions.len() <= 128
        && post
            .mentions
            .iter()
            .all(|name| mentions.insert(name) && ChannelPrincipal::new(name.as_str()).is_ok())
}
