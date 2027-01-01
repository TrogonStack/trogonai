use crate::Base64DataError;

/// Screenshot bytes are missing, not valid base64, or exceed the harness image limit.
#[derive(Debug, Clone, Eq, PartialEq, thiserror::Error)]
pub enum DeviceScreenshotError {
    #[error("screenshot is empty")]
    Empty,
    #[error("screenshot is not base64")]
    InvalidBase64(#[source] Base64DataError),
    #[error("screenshot exceeds {max} bytes")]
    TooLarge { max: usize },
}
