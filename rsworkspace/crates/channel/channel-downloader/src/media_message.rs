use trogon_channel::{Attachment, PlatformUserId, SafeToken};

/// One file a message carries: what the bridge announces, and how to fetch it.
#[derive(Clone)]
pub struct MediaFile {
    /// The attachment as the bridge announces it; its handle names the file's
    /// record.
    pub attachment: Attachment,
    /// What the platform's [`FetchFile`](crate::FetchFile) redeems: the handle
    /// itself for Telegram, a download URL for platforms that serve files by
    /// URL. Read only by the fetcher, never stored, logged or debug-printed.
    pub source: String,
}

/// The source is left out: a download URL may be signed, opening the file for
/// whoever holds it.
impl std::fmt::Debug for MediaFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaFile")
            .field("attachment", &self.attachment)
            .finish_non_exhaustive()
    }
}

/// The files one raw platform message carries, and where they were sent.
#[derive(Debug, Clone)]
pub struct MediaMessage {
    /// The chat the bridge files the message under, as its endpoint token.
    /// It must be the bridge's own, or the downloader checks the wrong chat's
    /// principal.
    pub chat: SafeToken,
    /// Who sent it, when the platform says. Asked only to learn whether the
    /// bridge may yet open an unlinked chat for them.
    pub sender: Option<PlatformUserId>,
    /// Every file in the message, each fetched and recorded on its own.
    pub files: Vec<MediaFile>,
}

/// A platform's reading of its own raw messages: the only thing the
/// downloader asks of it besides fetching.
#[allow(async_fn_in_trait)]
pub trait ParseMedia {
    /// A failure worth another delivery, such as a lookup the platform's API
    /// could not answer this time. A message that is simply not media is
    /// `Ok(None)`.
    type Error: std::error::Error + 'static;

    /// The files in `body`, a raw message as the gateway stored it, or `None`
    /// when it carries none the downloader should fetch.
    async fn media(&self, body: &[u8]) -> Result<Option<MediaMessage>, Self::Error>;
}
