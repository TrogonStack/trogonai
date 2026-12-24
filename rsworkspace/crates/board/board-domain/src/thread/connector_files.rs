use serde::{Deserialize, Serialize};

use super::ThreadError;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "FileStatus", into = "FileStatus")]
pub struct ConnectorFiles(FileStatus);

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", content = "ids", rename_all = "snake_case")]
enum FileStatus {
    Unspecified,
    Refused,
    Sent(Vec<String>),
}

impl ConnectorFiles {
    pub fn unspecified() -> Self {
        Self(FileStatus::Unspecified)
    }
    pub fn refused() -> Self {
        Self(FileStatus::Refused)
    }
    pub fn sent(ids: Vec<String>) -> Result<Self, ThreadError> {
        FileStatus::Sent(ids).try_into()
    }
    pub fn is_unspecified(&self) -> bool {
        matches!(self.0, FileStatus::Unspecified)
    }
    pub fn as_wire(&self) -> Option<Option<Vec<String>>> {
        match &self.0 {
            FileStatus::Unspecified => None,
            FileStatus::Refused => Some(None),
            FileStatus::Sent(ids) => Some(Some(ids.clone())),
        }
    }
}

impl TryFrom<FileStatus> for ConnectorFiles {
    type Error = ThreadError;
    fn try_from(status: FileStatus) -> Result<Self, Self::Error> {
        if let FileStatus::Sent(ids) = &status
            && (ids.len() > 10
                || ids
                    .iter()
                    .any(|id| !(1..=300).contains(&id.encode_utf16().count()) || id.contains('\0')))
        {
            return Err(ThreadError::Invalid("connector file receipt"));
        }
        Ok(Self(status))
    }
}

impl From<ConnectorFiles> for FileStatus {
    fn from(value: ConnectorFiles) -> Self {
        value.0
    }
}
