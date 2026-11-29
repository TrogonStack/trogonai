use teloxide::Bot;
use teloxide::net::Download as _;
use teloxide::requests::Requester as _;
use teloxide::types::FileId;
use trogon_channel::PlatformRef;

/// Why a file could not be fetched, sorted by whether trying again could help.
#[derive(Debug, thiserror::Error)]
pub enum FetchError<E: std::error::Error + 'static> {
    #[error("the file is {size} bytes, over the {max}-byte limit")]
    TooLarge { size: u64, max: u64 },
    /// Telegram refused: the handle is unknown, or the file is beyond what the
    /// Bot API serves. Asking again gets the same answer.
    #[error("Telegram refused the file")]
    Refused(#[source] E),
    /// The network, a timeout, a rate limit: worth another delivery.
    #[error("the file could not be fetched this time")]
    Transient(#[source] E),
}

/// Redeem a platform handle for its bytes, up to `max` of them. One
/// operation: the only thing the downloader asks of a platform.
#[allow(async_fn_in_trait)]
pub trait FetchFile {
    type Error: std::error::Error + 'static;

    async fn fetch(&self, handle: &PlatformRef, max: u64) -> Result<Vec<u8>, FetchError<Self::Error>>;
}

/// Why the Bot API could not hand a file over.
#[derive(Debug, thiserror::Error)]
pub enum TelegramFetchError {
    #[error(transparent)]
    Request(#[from] teloxide::RequestError),
    #[error(transparent)]
    Download(#[from] teloxide::DownloadError),
}

/// [`FetchFile`] over the Bot API: `getFile` for the path, then the download.
pub struct TelegramFiles {
    bot: Bot,
}

impl TelegramFiles {
    pub fn new(bot: Bot) -> Self {
        Self { bot }
    }
}

impl FetchFile for TelegramFiles {
    type Error = TelegramFetchError;

    async fn fetch(&self, handle: &PlatformRef, max: u64) -> Result<Vec<u8>, FetchError<Self::Error>> {
        let file = match self.bot.get_file(FileId(handle.as_str().to_string())).await {
            Ok(file) => file,
            Err(e @ teloxide::RequestError::Api(_)) => return Err(FetchError::Refused(e.into())),
            Err(e) => return Err(FetchError::Transient(e.into())),
        };
        let size = u64::from(file.meta.size);
        if size > max {
            return Err(FetchError::TooLarge { size, max });
        }
        let mut bytes = Vec::with_capacity(usize::try_from(size).unwrap_or(0));
        self.bot
            .download_file(&file.path, &mut bytes)
            .await
            .map_err(|e| FetchError::Transient(e.into()))?;
        Ok(bytes)
    }
}
