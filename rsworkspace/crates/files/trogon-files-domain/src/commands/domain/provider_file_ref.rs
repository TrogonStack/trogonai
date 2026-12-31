use std::num::NonZeroU64;

use trogonai_proto::files::types_v1alpha1 as types;
use trogonai_proto::files::types_v1alpha1::__buffa::oneof::provider_file_ref::Kind;

use super::text::{TextFieldError, bounded_text};
use crate::constants::{GITHUB_NAME_MAX_LEN, REVISION_MAX_LEN, SLACK_ID_MAX_LEN};

/// Where a file lives at its provider (ADR#0108, section 2). Identity fields
/// form the `FileImportId`; locator fields only help the fetcher reach the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderFileRef {
    SlackFile(SlackFileRef),
    GitHubReleaseAsset(GitHubReleaseAssetRef),
}

/// A Slack file, as seen by the Slack team that received it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackFileRef {
    team_id: String,
    file_id: String,
    provider_revision: Option<String>,
}

/// A GitHub release asset, as seen by the GitHub App installation that
/// received it. `owner` and `repo` are locators: a repository rename changes
/// them but not the import.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubReleaseAssetRef {
    installation_id: NonZeroU64,
    repository_id: NonZeroU64,
    asset_id: NonZeroU64,
    owner: String,
    repo: String,
    provider_revision: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProviderFileRefError {
    #[error("provider_ref must name a supported provider file")]
    MissingKind,
    #[error("{field} must be greater than zero")]
    ZeroId { field: &'static str },
    #[error(transparent)]
    Text(#[from] TextFieldError),
}

impl SlackFileRef {
    pub fn new(
        team_id: impl Into<String>,
        file_id: impl Into<String>,
        provider_revision: Option<String>,
    ) -> Result<Self, ProviderFileRefError> {
        Ok(Self {
            team_id: bounded_text("slack_file.team_id", team_id, SLACK_ID_MAX_LEN)?,
            file_id: bounded_text("slack_file.file_id", file_id, SLACK_ID_MAX_LEN)?,
            provider_revision: revision("slack_file.provider_revision", provider_revision)?,
        })
    }

    pub fn team_id(&self) -> &str {
        &self.team_id
    }

    pub fn file_id(&self) -> &str {
        &self.file_id
    }

    pub fn provider_revision(&self) -> Option<&str> {
        self.provider_revision.as_deref()
    }
}

impl GitHubReleaseAssetRef {
    pub fn new(
        installation_id: u64,
        repository_id: u64,
        asset_id: u64,
        owner: impl Into<String>,
        repo: impl Into<String>,
        provider_revision: Option<String>,
    ) -> Result<Self, ProviderFileRefError> {
        Ok(Self {
            installation_id: non_zero("github_release_asset.installation_id", installation_id)?,
            repository_id: non_zero("github_release_asset.repository_id", repository_id)?,
            asset_id: non_zero("github_release_asset.asset_id", asset_id)?,
            owner: bounded_text("github_release_asset.owner", owner, GITHUB_NAME_MAX_LEN)?,
            repo: bounded_text("github_release_asset.repo", repo, GITHUB_NAME_MAX_LEN)?,
            provider_revision: revision("github_release_asset.provider_revision", provider_revision)?,
        })
    }

    pub fn installation_id(&self) -> NonZeroU64 {
        self.installation_id
    }

    pub fn repository_id(&self) -> NonZeroU64 {
        self.repository_id
    }

    pub fn asset_id(&self) -> NonZeroU64 {
        self.asset_id
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn repo(&self) -> &str {
        &self.repo
    }

    pub fn provider_revision(&self) -> Option<&str> {
        self.provider_revision.as_deref()
    }
}

impl ProviderFileRef {
    /// The domain-separated identity encoding the `FileImportId` hashes: every
    /// field follows its big-endian u64 length, as Board's gateway ingress
    /// encodes its command id inputs (ADR#0108, section 2). Locator fields are
    /// left out.
    pub(crate) fn write_identity(&self, out: &mut Vec<u8>) {
        match self {
            Self::SlackFile(slack) => {
                write_field(out, b"slack_file");
                write_field(out, slack.team_id.as_bytes());
                write_field(out, slack.file_id.as_bytes());
                write_revision(out, slack.provider_revision.as_deref());
            }
            Self::GitHubReleaseAsset(asset) => {
                write_field(out, b"github_release_asset");
                write_field(out, &asset.installation_id.get().to_be_bytes());
                write_field(out, &asset.repository_id.get().to_be_bytes());
                write_field(out, &asset.asset_id.get().to_be_bytes());
                write_revision(out, asset.provider_revision.as_deref());
            }
        }
    }

    /// Whether both references name the same provider file. Locators such as
    /// a GitHub repository's owner and name are left out, so a renamed
    /// repository still names the same import (ADR#0108, section 2).
    pub fn same_identity(&self, other: &Self) -> bool {
        self.matches_identity(&other.to_proto())
    }

    pub(crate) fn matches_identity(&self, recorded: &types::ProviderFileRef) -> bool {
        match (self, recorded.kind.as_ref()) {
            (Self::SlackFile(slack), Some(Kind::SlackFile(other))) => {
                slack.team_id == other.team_id
                    && slack.file_id == other.file_id
                    && slack.provider_revision == other.provider_revision
            }
            (Self::GitHubReleaseAsset(asset), Some(Kind::GithubReleaseAsset(other))) => {
                asset.installation_id.get() == other.installation_id
                    && asset.repository_id.get() == other.repository_id
                    && asset.asset_id.get() == other.asset_id
                    && asset.provider_revision == other.provider_revision
            }
            _ => false,
        }
    }

    pub fn to_proto(&self) -> types::ProviderFileRef {
        let kind = match self {
            Self::SlackFile(slack) => Kind::SlackFile(Box::new(types::SlackFileRef {
                team_id: slack.team_id.clone(),
                file_id: slack.file_id.clone(),
                provider_revision: slack.provider_revision.clone(),
            })),
            Self::GitHubReleaseAsset(asset) => Kind::GithubReleaseAsset(Box::new(types::GitHubReleaseAssetRef {
                installation_id: asset.installation_id.get(),
                repository_id: asset.repository_id.get(),
                asset_id: asset.asset_id.get(),
                owner: asset.owner.clone(),
                repo: asset.repo.clone(),
                provider_revision: asset.provider_revision.clone(),
            })),
        };
        types::ProviderFileRef { kind: Some(kind) }
    }
}

impl TryFrom<&types::ProviderFileRef> for ProviderFileRef {
    type Error = ProviderFileRefError;

    fn try_from(value: &types::ProviderFileRef) -> Result<Self, Self::Error> {
        match value.kind.as_ref().ok_or(ProviderFileRefError::MissingKind)? {
            Kind::SlackFile(slack) => Ok(Self::SlackFile(SlackFileRef::new(
                slack.team_id.clone(),
                slack.file_id.clone(),
                slack.provider_revision.clone(),
            )?)),
            Kind::GithubReleaseAsset(asset) => Ok(Self::GitHubReleaseAsset(GitHubReleaseAssetRef::new(
                asset.installation_id,
                asset.repository_id,
                asset.asset_id,
                asset.owner.clone(),
                asset.repo.clone(),
                asset.provider_revision.clone(),
            )?)),
        }
    }
}

fn non_zero(field: &'static str, value: u64) -> Result<NonZeroU64, ProviderFileRefError> {
    NonZeroU64::new(value).ok_or(ProviderFileRefError::ZeroId { field })
}

fn revision(field: &'static str, value: Option<String>) -> Result<Option<String>, ProviderFileRefError> {
    Ok(value
        .map(|value| bounded_text(field, value, REVISION_MAX_LEN))
        .transpose()?)
}

pub(crate) fn write_field(out: &mut Vec<u8>, value: &[u8]) {
    out.extend_from_slice(&(value.len() as u64).to_be_bytes());
    out.extend_from_slice(value);
}

/// Writes the optional revision behind a presence marker, so "no revision" and
/// an empty revision can never encode the same way.
fn write_revision(out: &mut Vec<u8>, revision: Option<&str>) {
    match revision {
        None => write_field(out, b"no_revision"),
        Some(revision) => {
            write_field(out, b"revision");
            write_field(out, revision.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests;
