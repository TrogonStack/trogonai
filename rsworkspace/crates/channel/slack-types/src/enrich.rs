use std::collections::{HashMap, HashSet};

use crate::events::SessionType;

pub fn compute_session_key(
    session_type: &SessionType,
    channel_id: &str,
    user_id: &str,
    thread_ts: Option<&str>,
) -> Option<String> {
    let key = match session_type {
        SessionType::Direct => format!("slack:dm:{}", user_id),
        SessionType::Channel => match thread_ts {
            Some(tts) => format!("slack:channel:{}:thread:{}", channel_id, tts),
            None => format!("slack:channel:{}", channel_id),
        },
        SessionType::Group => match thread_ts {
            Some(tts) => format!("slack:group:{}:thread:{}", channel_id, tts),
            None => format!("slack:group:{}", channel_id),
        },
    };
    Some(key)
}

pub fn strip_bot_mention(text: &str, bot_user_id: Option<&str>) -> String {
    match bot_user_id {
        Some(uid) => text.replace(&format!("<@{}>", uid), "").trim().to_string(),
        None => text.trim().to_string(),
    }
}

/// Returns `true` when mention gating is active (message should be dropped
/// unless it contains an @mention of the bot).
#[allow(clippy::too_many_arguments)]
pub fn resolve_mention_gating(
    session_type: &SessionType,
    channel_id: &str,
    thread_ts: Option<&str>,
    mention_gating: bool,
    mention_gating_channels: &HashSet<String>,
    no_mention_channels: &HashSet<String>,
    text: &str,
    mention_patterns: &[String],
) -> bool {
    if matches!(session_type, SessionType::Direct) || thread_ts.is_some() {
        return false;
    }
    if !mention_patterns.is_empty() {
        let text_lower = text.to_lowercase();
        if mention_patterns.iter().any(|p| text_lower.contains(&p.to_lowercase())) {
            return false;
        }
    }
    if no_mention_channels.contains(channel_id) {
        return false;
    }
    if mention_gating_channels.contains(channel_id) {
        return true;
    }
    mention_gating
}

/// Replace `:name:` emoji shortcodes from the workspace's custom emoji list
/// with `:name: [custom emoji]` so an LLM can identify them.
pub fn annotate_custom_emoji(text: &str, custom_emoji: &HashMap<String, String>) -> String {
    if custom_emoji.is_empty() || !text.contains(':') {
        return text.to_string();
    }
    let mut result = text.to_string();
    for name in custom_emoji.keys() {
        let pattern = format!(":{name}:");
        if result.contains(&pattern) {
            result = result.replace(&pattern, &format!(":{name}: [custom emoji]"));
        }
    }
    result
}

#[cfg(test)]
mod tests;
