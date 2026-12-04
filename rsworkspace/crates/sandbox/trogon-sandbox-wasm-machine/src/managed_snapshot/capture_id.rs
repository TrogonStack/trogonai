#[derive(Debug)]
pub(crate) struct CaptureId(String);

#[derive(Debug, thiserror::Error)]
#[error("capture id must be a bounded ASCII identifier")]
pub(crate) struct InvalidCaptureIdError;

impl TryFrom<String> for CaptureId {
    type Error = InvalidCaptureIdError;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        if id.is_empty() || id.len() > 128 || !id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-') {
            return Err(InvalidCaptureIdError);
        }
        Ok(Self(id))
    }
}

impl CaptureId {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}
