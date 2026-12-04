#[cfg(test)]
mod tests;

use serde::Deserialize;
use trogon_channel::{Attachment, AttachmentKind, MimeType, PlatformRef};

use crate::constants::UNTYPED;
use crate::event::SlackEvent;

/// A file object in a message event. Only the fields a Slack consumer reads.
#[derive(Deserialize)]
pub(crate) struct FileWire {
    id: String,
    mimetype: Option<String>,
    size: Option<u64>,
    /// `hosted` for a file in Slack; `external` for a link to one elsewhere,
    /// `tombstone` for one deleted, `hidden_by_limit` for one a free
    /// workspace no longer shows.
    mode: Option<String>,
    #[serde(default)]
    is_external: bool,
    /// `slack_audio` for an audio clip recorded in Slack.
    subtype: Option<String>,
    url_private: Option<String>,
    url_private_download: Option<String>,
}

/// One file in a message: what the bridge announces, and where Slack serves
/// it.
pub struct SlackFile {
    /// Named by the file's id (`F…`): short, permanent, and the same in the
    /// bridge's announcement and the downloader's record.
    pub attachment: Attachment,
    /// Where Slack serves the file to a request that carries the bot token.
    pub url: String,
}

/// The URL is left out: it names the file and the workspace, and is of no use
/// to a log.
impl std::fmt::Debug for SlackFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlackFile")
            .field("attachment", &self.attachment)
            .finish_non_exhaustive()
    }
}

/// Every file in `event` Slack holds and serves, in the order it lists them.
///
/// Left out: a link to a file kept elsewhere, whose URL is not Slack's and
/// must never be sent the bot token; one deleted or hidden by a free
/// workspace's limit; and one whose event names it without saying where it
/// is (`file_access: check_file_info`, as in some Slack Connect channels),
/// which only `files.info` could find.
pub fn files_of(event: &SlackEvent) -> Vec<SlackFile> {
    event
        .files
        .iter()
        .filter(|file| {
            !file.is_external && !matches!(file.mode.as_deref(), Some("external" | "tombstone" | "hidden_by_limit"))
        })
        .filter_map(|file| {
            // `url_private_download` asks for the file as a download rather
            // than a page that shows it; either serves the same bytes.
            let url = file.url_private_download.as_ref().or(file.url_private.as_ref())?;
            let mime = file
                .mimetype
                .as_deref()
                .and_then(|raw| MimeType::new(raw).ok())
                .or_else(|| MimeType::new(UNTYPED).ok())?;
            Some(SlackFile {
                attachment: Attachment {
                    kind: kind_of(file.mimetype.as_deref(), file.subtype.as_deref()),
                    mime,
                    size: file.size,
                    platform_ref: PlatformRef::new(file.id.as_str()).ok()?,
                },
                url: url.clone(),
            })
        })
        .collect()
}

/// The kind of a file of media type `mimetype`. An audio clip recorded in
/// Slack is speech, the way a voice message is.
fn kind_of(mimetype: Option<&str>, subtype: Option<&str>) -> AttachmentKind {
    let family = mimetype.and_then(|raw| raw.split('/').next()).unwrap_or_default();
    match (family, subtype) {
        (_, Some("slack_audio")) => AttachmentKind::Voice,
        ("audio", _) => AttachmentKind::Audio,
        ("image", _) => AttachmentKind::Image,
        ("video", _) => AttachmentKind::Video,
        _ => AttachmentKind::Document,
    }
}
