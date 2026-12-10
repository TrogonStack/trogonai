use trogonai_proto::files::types_v1alpha1 as types;

use super::text::{TextFieldError, bounded_text};

const FILE_NAME_MAX_LEN: usize = 1024;
const MEDIA_TYPE_MAX_LEN: usize = 255;

/// What the provider said about a file before it was fetched. Nothing here is
/// trusted: the worker enforces `max_bytes` on the bytes it receives and sniffs
/// the media type it stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclaredFile {
    file_name: String,
    media_type: Option<String>,
    declared_size: Option<u64>,
}

impl DeclaredFile {
    pub fn new(
        file_name: impl Into<String>,
        media_type: Option<String>,
        declared_size: Option<u64>,
    ) -> Result<Self, TextFieldError> {
        let file_name = bounded_text("declared.file_name", file_name, FILE_NAME_MAX_LEN)?;
        let media_type = media_type
            .map(|media_type| bounded_text("declared.media_type", media_type, MEDIA_TYPE_MAX_LEN))
            .transpose()?;
        Ok(Self {
            file_name,
            media_type,
            declared_size,
        })
    }

    pub fn file_name(&self) -> &str {
        &self.file_name
    }

    pub fn media_type(&self) -> Option<&str> {
        self.media_type.as_deref()
    }

    pub fn declared_size(&self) -> Option<u64> {
        self.declared_size
    }

    pub fn to_proto(&self) -> types::DeclaredFile {
        types::DeclaredFile {
            file_name: self.file_name.clone(),
            media_type: self.media_type.clone(),
            declared_size: self.declared_size,
        }
    }
}

impl TryFrom<&types::DeclaredFile> for DeclaredFile {
    type Error = TextFieldError;

    fn try_from(value: &types::DeclaredFile) -> Result<Self, Self::Error> {
        Self::new(value.file_name.clone(), value.media_type.clone(), value.declared_size)
    }
}
