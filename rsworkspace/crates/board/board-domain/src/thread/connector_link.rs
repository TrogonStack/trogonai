use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ConnectorLinkInput")]
pub struct ConnectorLink(ConnectorLinkInput);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorLinkInput {
    pub url: String,
    pub message: Option<String>,
    pub snapshot: Option<ConnectorLinkSnapshotInput>,
    pub unavailable: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectorLinkSnapshotInput {
    pub author: String,
    pub text: String,
    pub created_at: Option<String>,
    pub files: Vec<ConnectorLinkFileInput>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectorLinkFileInput {
    pub name: String,
    pub url: Option<String>,
}

#[derive(Debug, Error)]
#[error("invalid connector link")]
pub struct ConnectorLinkError;

fn bounded(value: &str, min: usize, max: usize) -> bool {
    (min..=max).contains(&value.encode_utf16().count()) && !value.contains('\0')
}

impl TryFrom<ConnectorLinkInput> for ConnectorLink {
    type Error = ConnectorLinkError;
    fn try_from(input: ConnectorLinkInput) -> Result<Self, Self::Error> {
        let valid = bounded(&input.url, 1, 4000)
            && input.message.as_deref().is_none_or(|id| bounded(id, 1, usize::MAX))
            && input
                .unavailable
                .as_deref()
                .is_none_or(|reason| bounded(reason, 0, 300))
            && input.snapshot.as_ref().is_none_or(|snapshot| {
                bounded(&snapshot.author, 1, 256)
                    && bounded(&snapshot.text, 0, 10000)
                    && snapshot.created_at.as_deref().is_none_or(|at| bounded(at, 0, 64))
                    && snapshot.files.len() <= 20
                    && snapshot.files.iter().all(|file| {
                        bounded(&file.name, 1, 1000) && file.url.as_deref().is_none_or(|url| bounded(url, 0, 4000))
                    })
            });
        if !valid {
            return Err(ConnectorLinkError);
        }
        Ok(Self(input))
    }
}
