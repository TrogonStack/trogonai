use std::fmt;

use trogonai_proto::files::types_v1alpha1 as types;
use uuid::Uuid;

use super::provider_file_ref::write_field;
use super::{ProviderFileRef, TenantAccount};
use crate::constants::FILE_IMPORT_ID_NAMESPACE;

/// Names one `FileImport` stream: a UUIDv5 under the Files namespace over the
/// tenant and the provider file's identity fields (ADR#0108, section 2). The
/// same provider file requested again in the same tenant always lands on the
/// same import, so it is downloaded and stored once.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FileImportId {
    uuid: Uuid,
    text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FileImportIdError {
    #[error("file_import_id '{raw}' is not a UUID")]
    NotUuid { raw: String },
    #[error("file_import_id '{raw}' is not a version 5 UUID")]
    NotVersion5 { raw: String },
}

impl FileImportId {
    /// The rule `derive` applies.
    pub const IDENTITY_VERSION: types::FileImportIdentityVersion =
        types::FileImportIdentityVersion::FILE_IMPORT_IDENTITY_VERSION_V1;

    /// Derives the id of `provider_ref` within `tenant`.
    pub fn derive(tenant: &TenantAccount, provider_ref: &ProviderFileRef) -> Self {
        Self::from_uuid(Uuid::new_v5(
            &FILE_IMPORT_ID_NAMESPACE,
            &canonical_name(tenant, provider_ref),
        ))
    }

    /// Parses an id carried by a command or an event.
    pub fn parse(raw: &str) -> Result<Self, FileImportIdError> {
        let uuid = Uuid::parse_str(raw).map_err(|_| FileImportIdError::NotUuid { raw: raw.to_string() })?;
        if uuid.get_version_num() != 5 {
            return Err(FileImportIdError::NotVersion5 { raw: raw.to_string() });
        }
        Ok(Self::from_uuid(uuid))
    }

    fn from_uuid(uuid: Uuid) -> Self {
        Self {
            uuid,
            text: uuid.hyphenated().to_string(),
        }
    }

    pub fn as_uuid(&self) -> &Uuid {
        &self.uuid
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    pub fn to_proto(&self) -> types::FileImportId {
        types::FileImportId {
            value: self.text.clone(),
        }
    }

    /// Whether `proto` names this same import.
    pub fn matches(&self, proto: &types::FileImportId) -> bool {
        Uuid::parse_str(&proto.value).is_ok_and(|uuid| uuid == self.uuid)
    }
}

/// The UUIDv5 name: the tenant, then the provider file's identity fields, each
/// after its length.
fn canonical_name(tenant: &TenantAccount, provider_ref: &ProviderFileRef) -> Vec<u8> {
    let mut canonical = Vec::new();
    write_field(&mut canonical, tenant.as_str().as_bytes());
    provider_ref.write_identity(&mut canonical);
    canonical
}

impl AsRef<str> for FileImportId {
    fn as_ref(&self) -> &str {
        &self.text
    }
}

impl TryFrom<&types::FileImportId> for FileImportId {
    type Error = FileImportIdError;

    fn try_from(value: &types::FileImportId) -> Result<Self, Self::Error> {
        Self::parse(&value.value)
    }
}

impl fmt::Display for FileImportId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

#[cfg(test)]
mod tests;
