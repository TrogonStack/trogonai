use std::collections::BTreeSet;

use trogon_team::{CHANNEL_HISTORY_LIMIT, ChannelPrincipal, MessageId};
use trogonai_proto::teams::{ChannelPost, ChannelPostCapacity, ReadChannelResponse};

use crate::constants::RECOVERY_REVISION_MAX;

/// Check an unread response against the request before displaying any post.
///
/// Another client can advance the durable cursor between pages. Neither
/// that cursor nor the exclusive continuation may be crossed backwards.
///
/// A successor must differ from the channel named in the read request.
///
/// `recovery_available = true` is accepted only in the recovery revision
/// window and never alongside available or low post capacity.
pub fn valid_channel_page(
    page: &ReadChannelResponse,
    limit: u32,
    after_revision: Option<u64>,
    source_channel_id: &str,
) -> bool {
    let (Some(revision), Some(joined), Some(archived)) = (page.revision, page.joined, page.archived) else {
        return false;
    };
    if revision == 0
        || !(1..=128).contains(&limit)
        || page.posts.len() > limit as usize
        || after_revision.is_some_and(|after| after == 0 || after > revision)
        || (archived && page.post_capacity.is_some())
        || !valid_successor(page.successor_channel_id.as_deref(), archived, source_channel_id)
        || !valid_recovery(page, revision)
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

fn valid_recovery(page: &ReadChannelResponse, revision: u64) -> bool {
    if page.recovery_available != Some(true) {
        return true;
    }
    // A recovery event changes the channel revision, never a post position.
    let tip = CHANNEL_HISTORY_LIMIT.get();
    (tip..=RECOVERY_REVISION_MAX).contains(&revision)
        && page.cursor.is_none_or(|cursor| cursor <= tip)
        && page
            .posts
            .iter()
            .all(|post| post.revision.is_some_and(|position| position <= tip))
        && page
            .post_capacity
            .is_none_or(|value| value.as_known() == Some(ChannelPostCapacity::Exhausted))
}

fn valid_successor(successor: Option<&str>, archived: bool, source_channel_id: &str) -> bool {
    successor.is_none_or(|id| {
        archived
            && id != source_channel_id
            && !id.is_empty()
            && id.trim() == id
            && id.len() <= 128
            && !id.chars().any(char::is_control)
    })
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

#[cfg(test)]
mod tests;
