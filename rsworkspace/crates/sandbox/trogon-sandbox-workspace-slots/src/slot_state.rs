use std::{
    fs::{self, File, OpenOptions},
    io::ErrorKind,
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tempfile::NamedTempFile;
use trogon_sandbox_workspace_index::IndexWitness;

use crate::{
    BranchName, RepositoryId, Reservation, ReservationId, Revision, SlotError,
    directory::{DirectoryIdentity, private_owner},
};

#[derive(Clone, Eq, PartialEq, Deserialize, Serialize)]
pub(crate) struct AcquireInputs {
    pub(crate) repository: RepositoryId,
    pub(crate) template_key: String,
    pub(crate) revision: Revision,
    pub(crate) branch: Option<BranchName>,
    #[serde(default, skip_serializing_if = "CheckoutMode::is_workspace")]
    pub(crate) checkout: CheckoutMode,
}

#[derive(Clone, Copy, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckoutMode {
    #[default]
    Workspace,
    Clone,
    SharedClone,
}

impl CheckoutMode {
    fn is_workspace(&self) -> bool {
        *self == Self::Workspace
    }
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum SlotState {
    Free {
        directory: DirectoryIdentity,
    },
    Preparing {
        id: ReservationId,
        original: DirectoryIdentity,
        replacement: Option<DirectoryIdentity>,
    },
    Ready {
        inputs: AcquireInputs,
        reservation: Reservation,
        directory: DirectoryIdentity,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index_witness: Option<Box<IndexWitness>>,
    },
    Releasing {
        id: ReservationId,
        directory: DirectoryIdentity,
    },
}

impl SlotState {
    pub(crate) fn reservation_id(&self) -> Option<ReservationId> {
        match self {
            Self::Free { .. } => None,
            Self::Preparing { id, .. } | Self::Releasing { id, .. } => Some(*id),
            Self::Ready { reservation, .. } => Some(reservation.id),
        }
    }

    pub(crate) fn check_directory(&self, observed: DirectoryIdentity) -> bool {
        match self {
            Self::Free { directory } | Self::Ready { directory, .. } | Self::Releasing { directory, .. } => {
                observed == *directory
            }
            Self::Preparing {
                original, replacement, ..
            } => observed == *original || *replacement == Some(observed),
        }
    }
}

pub(crate) fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>, SlotError> {
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || !private_owner(&metadata) {
        return Err(SlotError::UntrustedPath(path.to_path_buf()));
    }
    Ok(Some(serde_json::from_reader(file)?))
}

pub(crate) fn write<T: Serialize>(path: &Path, value: &T) -> Result<(), SlotError> {
    let parent = path.parent().ok_or(SlotError::InvalidRoot)?;
    let mut staging = NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut staging, value)?;
    staging.as_file().sync_all()?;
    staging.persist(path).map_err(|error| error.error)?;
    File::open(parent)?.sync_all()?;
    Ok(())
}

pub(crate) fn remove_staging(path: &Path) -> Result<(), SlotError> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}
