//! What a Slack message carries beyond its text: the users it mentions, the
//! Slack messages it links to or forwards, and the files it shares.
//!
//! Everything here is a pure function of the event payload, so the translator
//! stays deterministic and the executor only resolves Board ids.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use chrono::{DateTime, SecondsFormat};
use regex::Regex;
use trogonai_proto::board::threads::v1::{Attachment, ConnectorLinkFile, ConnectorLinkSnapshot};
use trogonai_proto::files::types_v1alpha1::{__buffa::oneof::provider_file_ref::Kind, SlackFileRef};

use super::constants::{
    MAX_AUTHOR, MAX_FILE_ID, MAX_FILE_NAME, MAX_LINK_FILES, MAX_LINKS, MAX_MENTIONED, MAX_TEAM_ID, MAX_TEXT, MAX_URL,
};
use super::payload::{SlackAttachment, SlackFile, SlackMessageEvent};
use crate::attachments::ATTACHMENTS_PER_MESSAGE_LIMIT;
use crate::connector_import::utf16_prefix_end;
use crate::gateway_ingress::provider_files::ProviderFile;

/// A Slack message permalink, as Slack writes it in mrkdwn. Slack escapes `&`
/// in text as `&amp;`, so the query keeps either spelling.
static PERMALINK: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
    Regex::new(
        r"https://[a-z0-9-]+(?:\.enterprise)?\.slack\.com/archives/([A-Z0-9]+)/p(\d{10})(\d{6})((?:\?|&amp;|&)[^\s|>]*)?",
    )
});

/// A user mention in mrkdwn: `<@U0123>` or `<@U0123|label>`.
static MENTION: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| Regex::new(r"<@([A-Z0-9_]+)(?:\|[^<>]*)?>"));

static THREAD_TS: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| Regex::new(r"[?&]thread_ts=(\d+\.\d+)"));

/// A Slack message another message links to or forwards.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SlackLink {
    pub url: String,
    /// The linked message's channel.
    pub channel: String,
    /// The linked message's ts.
    pub message_ts: String,
    /// The linked message's thread ts, which is its own ts for a root.
    pub thread_ts: String,
    /// What Slack showed of the linked message, when it attached an unfurl or a forward.
    pub snapshot: Option<ConnectorLinkSnapshot>,
}

/// Rewrites Slack user mentions into Board mention ids under `key`, returning
/// the text and the distinct mentioned Slack user ids in order of appearance.
/// Only the first [`MAX_MENTIONED`] distinct users become mentions; the rest
/// stay as `@U…` text. A mention glued to the word before it gets a space, so
/// Board reads it as a mention. The text is cut to [`MAX_TEXT`] after the
/// rewrite, which only lengthens it, never inside a mention, and a mention cut
/// off is dropped. NUL characters are removed.
pub(crate) fn mentions(key: &str, text: &str) -> (String, Vec<String>) {
    let Ok(mention) = MENTION.as_ref() else {
        return (truncate(text, MAX_TEXT), Vec::new());
    };
    let text = &text.replace('\0', "");
    let mut users: Vec<String> = Vec::new();
    let mut rewritten = String::with_capacity(text.len());
    let mut tokens = Vec::new();
    let mut copied = 0;
    for found in mention.captures_iter(text) {
        let (Some(whole), Some(user)) = (found.get(0), found.get(1)) else {
            continue;
        };
        rewritten.push_str(&text[copied..whole.start()]);
        copied = whole.end();
        let user = user.as_str();
        let known = users.iter().any(|seen| seen == user);
        if !known && users.len() == MAX_MENTIONED {
            rewritten.push('@');
            rewritten.push_str(user);
            continue;
        }
        if !known {
            users.push(user.to_owned());
        }
        if rewritten
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '@' | '\\'))
        {
            rewritten.push(' ');
        }
        let start = rewritten.len();
        rewritten.push_str(&mention_token(key, user));
        tokens.push(start..rewritten.len());
    }
    rewritten.push_str(&text[copied..]);
    let mut end = utf16_prefix_end(&rewritten, MAX_TEXT);
    if let Some(token) = tokens.iter().find(|token| token.start < end && end < token.end) {
        end = token.start;
    }
    rewritten.truncate(end);
    users.retain(|user| rewritten.contains(&mention_token(key, user)));
    (rewritten, users)
}

fn mention_token(key: &str, user: &str) -> String {
    format!("@[{key}:user:{user}]")
}

/// `value` without NUL characters, cut to `max` UTF-16 code units.
fn truncate(value: &str, max: usize) -> String {
    let mut units = 0;
    value
        .chars()
        .filter(|c| *c != '\0')
        .take_while(|c| {
            units += c.len_utf16();
            units <= max
        })
        .collect()
}

/// A Slack ts as the ISO time a link snapshot shows.
fn ts_time(ts: &str) -> Option<String> {
    let (seconds, fraction) = ts.split_once('.').unwrap_or((ts, ""));
    let seconds: i64 = seconds.parse().ok()?;
    let digits: String = fraction.chars().take(9).collect();
    let nanos = if digits.is_empty() {
        0
    } else {
        digits.parse::<u32>().ok()? * 10u32.pow(9 - u32::try_from(digits.len()).ok()?)
    };
    Some(DateTime::from_timestamp(seconds, nanos)?.to_rfc3339_opts(SecondsFormat::Millis, true))
}

fn link_files(files: &[SlackFile]) -> Vec<ConnectorLinkFile> {
    files
        .iter()
        .take(MAX_LINK_FILES)
        .map(|file| ConnectorLinkFile {
            name: truncate(file.display_name(), MAX_FILE_NAME),
            url: file
                .permalink
                .as_deref()
                .filter(|url| !url.is_empty())
                .map(|url| truncate(url, MAX_URL)),
        })
        .collect()
}

fn snapshot(attachment: &SlackAttachment, ts: &str) -> ConnectorLinkSnapshot {
    let author = [
        attachment.author_subname.as_deref(),
        attachment.author_name.as_deref(),
        attachment.author_id.as_deref(),
    ]
    .into_iter()
    .flatten()
    .find(|author| !author.is_empty())
    .unwrap_or("someone");
    ConnectorLinkSnapshot {
        author: truncate(author, MAX_AUTHOR),
        text: truncate(attachment.text.as_deref().unwrap_or_default(), MAX_TEXT),
        created_at: ts_time(attachment.ts.as_deref().unwrap_or(ts)),
        files: link_files(&attachment.files),
    }
}

struct Permalink {
    url: String,
    channel: String,
    ts: String,
    thread: String,
}

/// The Slack message `url` names, when it is a permalink from its start.
fn permalink(url: &str) -> Option<Permalink> {
    let found = PERMALINK.as_ref().ok()?.captures(url)?;
    if found.get(0)?.start() != 0 {
        return None;
    }
    Some(permalink_of(&found))
}

fn permalink_of(found: &regex::Captures<'_>) -> Permalink {
    let ts = format!("{}.{}", &found[2], &found[3]);
    let query = found.get(4).map(|query| query.as_str().replace("&amp;", "&"));
    let thread = query
        .as_deref()
        .and_then(|query| THREAD_TS.as_ref().ok()?.captures(query))
        .map_or_else(|| ts.clone(), |captures| captures[1].to_owned());
    Permalink {
        url: found[0].replace("&amp;", "&"),
        channel: found[1].to_owned(),
        ts,
        thread,
    }
}

/// Every Slack message `text` links to, in order, with the unfurl Slack
/// attached for it, then the messages the event forwards. A forward's shared
/// message lives only in its `is_share` attachments.
pub(crate) fn links(text: &str, attachments: &[SlackAttachment]) -> Vec<SlackLink> {
    let mut links: Vec<SlackLink> = Vec::new();
    let mut add = |found: Permalink, attachment: Option<&SlackAttachment>| {
        if let Some(known) = links.iter_mut().find(|link| {
            link.url == found.url
                || (link.channel == found.channel && link.thread_ts == found.thread && link.message_ts == found.ts)
        }) {
            if known.snapshot.is_none() {
                known.snapshot = attachment.map(|attachment| snapshot(attachment, &found.ts));
            }
            return;
        }
        if found.url.encode_utf16().count() > MAX_URL || links.len() == MAX_LINKS {
            return;
        }
        links.push(SlackLink {
            snapshot: attachment.map(|attachment| snapshot(attachment, &found.ts)),
            url: found.url,
            channel: found.channel,
            message_ts: found.ts,
            thread_ts: found.thread,
        });
    };
    if let Ok(pattern) = PERMALINK.as_ref() {
        for found in pattern.captures_iter(text) {
            let found = permalink_of(&found);
            let unfurl = attachments.iter().find(|attachment| {
                attachment.is_msg_unfurl
                    && ((attachment.channel_id.as_deref() == Some(found.channel.as_str())
                        && attachment.ts.as_deref() == Some(found.ts.as_str()))
                        || attachment
                            .from_url
                            .as_deref()
                            .is_some_and(|url| url.replace("&amp;", "&") == found.url))
            });
            add(found, unfurl);
        }
    }
    for attachment in attachments.iter().filter(|attachment| attachment.is_share) {
        let source = attachment
            .from_url
            .as_deref()
            .or(attachment.original_url.as_deref())
            .unwrap_or_default();
        if let Some(found) = permalink(source) {
            add(found, Some(attachment));
        }
    }
    links
}

/// What a forward with no text of its own says: the messages it shares,
/// quoted, so Board reads what was forwarded rather than an empty message.
pub(crate) fn forward_text(links: &[SlackLink]) -> String {
    links
        .iter()
        .filter_map(|link| link.snapshot.as_ref().map(|snapshot| (link, snapshot)))
        .map(|(link, snapshot)| {
            let text = snapshot.text.trim();
            let mut lines = text.split('\n');
            let first = lines.next().unwrap_or_default();
            let mut quoted = if opens_block(first) {
                vec![format!("> **{}**:", snapshot.author), format!("> {first}")]
            } else {
                vec![format!("> **{}**: {first}", snapshot.author)]
            };
            quoted.extend(lines.map(|line| format!("> {line}")));
            let mut quoted: Vec<String> = quoted.into_iter().map(|line| line.trim_end().to_owned()).collect();
            quoted.push(String::new());
            quoted.push(link.url.clone());
            quoted.join("\n")
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn opens_block(line: &str) -> bool {
    let numbered = line
        .find(|c: char| !c.is_ascii_digit())
        .filter(|end| *end > 0)
        .is_some_and(|end| line[end..].starts_with(". ") || line[end..].starts_with(") "));
    let heading = line
        .find(|c: char| c != '#')
        .filter(|end| (1..=6).contains(end))
        .is_some_and(|end| line[end..].starts_with(' '));
    line.starts_with("```")
        || line.starts_with("~~~")
        || line.starts_with("- ")
        || line.starts_with("* ")
        || line.starts_with("+ ")
        || line.starts_with('>')
        || line.starts_with('|')
        || numbered
        || heading
}

/// The files a message shares, as pending attachments Board keeps without
/// fetching. Left out on purpose: a link to a file kept elsewhere
/// (`is_external` or `mode: external`), whose bytes are not Slack's; a deleted
/// file (`tombstone`); and one past a free workspace's history limit
/// (`hidden_by_limit`). None of them is a file Slack serves. A file listed
/// twice is kept once.
pub(crate) fn attachments(team_id: &str, message: &SlackMessageEvent) -> Vec<Attachment> {
    if team_id.is_empty() || team_id.len() > MAX_TEAM_ID {
        return Vec::new();
    }
    let scope = format!(
        "slack:{team_id}:{}:{}",
        message.channel.as_deref().unwrap_or_default(),
        message.ts.as_deref().unwrap_or_default()
    );
    let mut seen = BTreeSet::new();
    message
        .files
        .iter()
        .filter(|file| {
            !file.is_external && !matches!(file.mode.as_deref(), Some("external" | "tombstone" | "hidden_by_limit"))
        })
        .filter_map(|file| {
            let id = file
                .id
                .as_deref()
                .filter(|id| valid_file_id(id))?;
            // The same file listed twice is one attachment, kept where it first appears.
            if !seen.insert(id) {
                return None;
            }
            let url = [file.url_private.as_deref(), file.permalink.as_deref()]
                .into_iter()
                .flatten()
                .find(|url| !url.is_empty());
            let file_ref = SlackFileRef {
                team_id: team_id.to_owned(),
                file_id: id.to_owned(),
                provider_revision: None,
            };
            Some(
                ProviderFile {
                    kind: Kind::SlackFile(Box::new(file_ref)),
                    url,
                    file_name: file.display_name(),
                    media_type: file.mimetype.as_deref(),
                    size: file.size,
                }
                .attachment(&scope, id),
            )
        })
        .take(ATTACHMENTS_PER_MESSAGE_LIMIT)
        .collect()
}

/// A Slack file id: ASCII letters and digits, such as `F0123ABC`. Anything
/// else, such as a NUL, would fail the whole message once stored, so the file
/// is skipped instead.
fn valid_file_id(id: &str) -> bool {
    if !id.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return false;
    }
    !id.is_empty() && id.len() <= MAX_FILE_ID
}

/// Everything the translator reads from one Slack message body.
pub(crate) struct SlackContent {
    pub(crate) text: String,
    pub(crate) mentions: Vec<String>,
    pub(crate) links: Vec<SlackLink>,
    pub(crate) files: Vec<Attachment>,
}

impl SlackContent {
    pub(crate) fn of(key: &str, team_id: &str, message: &SlackMessageEvent) -> Self {
        let raw = message.text.as_deref().unwrap_or_default();
        let links = links(raw, &message.attachments);
        let raw = if raw.trim().is_empty() {
            forward_text(&links)
        } else {
            raw.to_owned()
        };
        let (text, mentions) = mentions(key, &raw);
        Self {
            text,
            mentions,
            links,
            files: attachments(team_id, message),
        }
    }
}
