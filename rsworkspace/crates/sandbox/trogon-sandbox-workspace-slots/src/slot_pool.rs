use std::{
    fs::{self, File},
    num::NonZeroU16,
    path::{Path, PathBuf},
};

use fs2::FileExt;
use serde::Serialize;
use trogon_sandbox_workspace_index::IndexWitness;
use uuid::Uuid;

use crate::{
    BranchName, Commit, PoolConfig, RepositoryId, Reservation, ReservationId, Revision, SlotError,
    directory::{PrivateDirectory, create_private, ensure_private, nonblocking_lock, open_lock},
    git,
    slot_state::{self, AcquireInputs, CheckoutMode, SlotState},
};

pub struct SlotPool {
    config: PoolConfig,
    root: PrivateDirectory,
}

pub struct SlotMountGuard {
    _gate: File,
    index_witness: Option<IndexWitness>,
}

impl SlotMountGuard {
    #[must_use]
    pub fn take_index_witness(&mut self) -> Option<IndexWitness> {
        self.index_witness.take()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SlotStatus {
    Free,
    Preparing,
    Ready,
    Releasing,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct SlotStatusEntry {
    pub path: PathBuf,
    pub status: SlotStatus,
    pub reservation_id: Option<ReservationId>,
}

enum AcquireSlot {
    Existing(Reservation),
    New(Preparation),
}

struct Preparation {
    slot: u16,
    directory: PrivateDirectory,
    _gate: File,
}

struct Retirement {
    slot: u16,
    id: ReservationId,
    directory: PrivateDirectory,
    _gate: File,
}

impl SlotPool {
    pub fn initialize(config: PoolConfig) -> Result<Self, SlotError> {
        check_root_path(&config.root)?;
        ensure_private(&config.root)?;
        let pool = Self::at_root(config)?;
        let _lock = pool.lock()?;
        for name in ["templates", "slots", "state", "staging", "released"] {
            ensure_private(&pool.config.root.join(name))?;
        }
        let layout = pool.config.root.join("layout.json");
        match slot_state::read::<NonZeroU16>(&layout)? {
            Some(count) if count != pool.config.slot_count => return Err(SlotError::SlotCountMismatch),
            Some(_) => {}
            None => slot_state::write(&layout, &pool.config.slot_count)?,
        }
        for slot in pool.slots() {
            let path = pool.slot_directory(slot);
            if let Some(state) = slot_state::read::<SlotState>(&pool.state_path(slot))? {
                pool.check_directory(&path, &state)?;
                continue;
            }
            ensure_private(&path)?;
            let directory = PrivateDirectory::open(&path)?;
            directory.try_lock()?;
            if path.read_dir()?.next().transpose()?.is_some() {
                return Err(SlotError::UnexpectedContents);
            }
            PrivateDirectory::open(&pool.config.root.join("slots"))?.sync()?;
            pool.write_state(
                slot,
                &SlotState::Free {
                    directory: directory.identity(),
                },
            )?;
        }
        Ok(pool)
    }

    pub fn open(config: PoolConfig) -> Result<Self, SlotError> {
        check_root_path(&config.root)?;
        let pool = Self::at_root(config)?;
        let _lock = pool.lock()?;
        let count =
            slot_state::read::<NonZeroU16>(&pool.config.root.join("layout.json"))?.ok_or(SlotError::Uninitialized)?;
        if count != pool.config.slot_count {
            return Err(SlotError::SlotCountMismatch);
        }
        for name in ["templates", "slots", "state", "staging", "released"] {
            PrivateDirectory::open(&pool.config.root.join(name))?;
        }
        Ok(pool)
    }

    fn at_root(config: PoolConfig) -> Result<Self, SlotError> {
        let root = PrivateDirectory::open(&config.root)?;
        if config.root.canonicalize()?.as_os_str() != config.root.as_os_str() {
            return Err(SlotError::InvalidRoot);
        }
        Ok(Self { config, root })
    }

    #[must_use]
    pub fn granted_directories(&self) -> Vec<PathBuf> {
        self.slots().map(|slot| self.slot_directory(slot)).collect()
    }

    #[must_use]
    pub fn manages_path(&self, path: &Path) -> bool {
        self.slot_for_path(path).is_some()
    }

    pub fn status(&self) -> Result<Vec<SlotStatusEntry>, SlotError> {
        let _lock = self.lock()?;
        self.slots()
            .map(|slot| {
                let state = self.state(slot)?;
                let status = match state {
                    SlotState::Free { .. } => SlotStatus::Free,
                    SlotState::Preparing { .. } => SlotStatus::Preparing,
                    SlotState::Ready { .. } => SlotStatus::Ready,
                    SlotState::Releasing { .. } => SlotStatus::Releasing,
                };
                Ok(SlotStatusEntry {
                    path: self.slot_directory(slot),
                    status,
                    reservation_id: state.reservation_id(),
                })
            })
            .collect()
    }

    /// Matches a ready workspace to the repository and template recorded at acquisition.
    pub fn matches_workspace_reservation(
        &self,
        path: &Path,
        id: ReservationId,
        repository: &RepositoryId,
        remote: &str,
    ) -> Result<bool, SlotError> {
        let Some(slot) = self.slot_for_path(path) else {
            return Ok(false);
        };
        let Some(configured_remote) = self.config.repositories.get(repository) else {
            return Ok(false);
        };
        if configured_remote.as_str() != remote {
            return Ok(false);
        }
        let _lock = self.lock()?;
        match self.state(slot)? {
            SlotState::Ready {
                inputs,
                reservation,
                directory,
                ..
            } if reservation.id == id
                && inputs.checkout == CheckoutMode::Workspace
                && inputs.repository == *repository
                && inputs.template_key == configured_remote.template_key() =>
            {
                PrivateDirectory::open(path)?.require(directory)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    pub fn acquire(
        &self,
        repository: &RepositoryId,
        revision: &Revision,
        branch: Option<&BranchName>,
    ) -> Result<Reservation, SlotError> {
        self.acquire_with_id(ReservationId::generate(), repository, revision, branch)
    }

    pub fn acquire_with_id(
        &self,
        id: ReservationId,
        repository: &RepositoryId,
        revision: &Revision,
        branch: Option<&BranchName>,
    ) -> Result<Reservation, SlotError> {
        self.acquire_checkout(id, repository, revision, branch, CheckoutMode::Workspace)
    }

    /// Materializes a pinned Clone workspace with a credential-free origin and detached HEAD.
    /// The reservation branch still names a local ref to the starting commit.
    pub fn acquire_clone_with_id(
        &self,
        id: ReservationId,
        repository: &RepositoryId,
        commit: &Commit,
    ) -> Result<Reservation, SlotError> {
        self.acquire_checkout(
            id,
            repository,
            &Revision::from(commit.clone()),
            None,
            CheckoutMode::Clone,
        )
    }

    /// Materializes a pinned Clone backed by a shared Git object directory.
    /// The runtime must bind the returned directory read-only at the crate's guest mount path.
    pub fn acquire_clone_with_shared_objects(
        &self,
        id: ReservationId,
        repository: &RepositoryId,
        commit: &Commit,
    ) -> Result<Reservation, SlotError> {
        self.acquire_checkout(
            id,
            repository,
            &Revision::from(commit.clone()),
            None,
            CheckoutMode::SharedClone,
        )
    }

    fn acquire_checkout(
        &self,
        id: ReservationId,
        repository: &RepositoryId,
        revision: &Revision,
        branch: Option<&BranchName>,
        checkout: CheckoutMode,
    ) -> Result<Reservation, SlotError> {
        let remote = self
            .config
            .repositories
            .get(repository)
            .ok_or_else(|| SlotError::UnknownRepository(repository.clone()))?;
        let inputs = AcquireInputs {
            repository: repository.clone(),
            template_key: remote.template_key(),
            revision: revision.clone(),
            branch: branch.cloned(),
            checkout,
        };
        let branch = match branch {
            Some(branch) => branch.clone(),
            None => format!("workspace/{}", Uuid::new_v4()).parse()?,
        };
        let preparation = match self.reserve(id, &inputs)? {
            AcquireSlot::Existing(reservation) => return Ok(reservation),
            AcquireSlot::New(preparation) => preparation,
        };
        let staged = self.staging(id);
        let result = (|| {
            create_private(&staged)?;
            let destination = staged.join("checkout");
            let checkout = git::materialize(
                &self.config.root.join("templates"),
                remote,
                revision,
                &branch,
                &destination,
                checkout,
                self.config.prepare_git_index,
            )?;
            let reservation = Reservation {
                id,
                path: self.slot_directory(preparation.slot),
                commit: checkout.commit,
                branch,
                shared_objects: checkout.shared_objects,
            };
            self.publish(&preparation, &reservation, inputs, &destination, checkout.index_witness)?;
            Ok(reservation)
        })();
        let preparation_slot = preparation.slot;
        drop(preparation);

        match result {
            Ok(reservation) => Ok(reservation),
            Err(preparation) => match self.rollback(preparation_slot, id) {
                Ok(()) => Err(preparation),
                Err(cleanup) => Err(SlotError::AcquisitionCleanup {
                    preparation: Box::new(preparation),
                    cleanup: Box::new(cleanup),
                }),
            },
        }
    }

    fn rollback(&self, slot: u16, id: ReservationId) -> Result<(), SlotError> {
        let retirement = {
            let _lock = self.lock()?;
            let state = self.state(slot)?;
            // A ready record may already be visible if its final directory sync failed.
            if !matches!(state, SlotState::Preparing { id: pending, .. } if pending == id) {
                return Ok(());
            }
            self.retire(slot, id, &state)?
        };
        self.finish_retirement(retirement)
    }

    fn reserve(&self, id: ReservationId, inputs: &AcquireInputs) -> Result<AcquireSlot, SlotError> {
        let _lock = self.lock()?;
        if self.released(id)? {
            return Err(SlotError::Released);
        }
        let mut free = None;
        for slot in self.slots() {
            let state = self.state(slot)?;
            if state.reservation_id() == Some(id) {
                return match state {
                    SlotState::Ready {
                        inputs: requested,
                        reservation,
                        directory,
                        ..
                    } if &requested == inputs => {
                        let path = self.slot_directory(slot);
                        PrivateDirectory::open(&path)?.require(directory)?;
                        Ok(AcquireSlot::Existing(reservation))
                    }
                    SlotState::Ready { .. } => Err(SlotError::ReservationMismatch),
                    _ => {
                        let _gate = self.slot_gate(slot)?;
                        Err(SlotError::Interrupted)
                    }
                };
            }
            if let SlotState::Free { directory } = state {
                free.get_or_insert((slot, directory));
            }
        }
        let (slot, identity) = free.ok_or(SlotError::Exhausted)?;
        let gate = self.slot_gate(slot)?;
        let path = self.slot_directory(slot);
        let directory = PrivateDirectory::open(&path)?;
        directory.try_lock()?;
        directory.require(identity)?;
        if path.read_dir()?.next().transpose()?.is_some() {
            return Err(SlotError::UnexpectedContents);
        }
        self.write_state(
            slot,
            &SlotState::Preparing {
                id,
                original: identity,
                replacement: None,
            },
        )?;
        Ok(AcquireSlot::New(Preparation {
            slot,
            directory,
            _gate: gate,
        }))
    }

    fn publish(
        &self,
        preparation: &Preparation,
        reservation: &Reservation,
        inputs: AcquireInputs,
        destination: &Path,
        index_witness: Option<IndexWitness>,
    ) -> Result<(), SlotError> {
        let _lock = self.lock()?;
        let slot = preparation.slot;
        let original = preparation.directory.identity();
        preparation.directory.check_identity()?;
        let replacement = PrivateDirectory::open(destination)?.identity();
        let id = reservation.id;
        self.write_state(
            slot,
            &SlotState::Preparing {
                id,
                original,
                replacement: Some(replacement),
            },
        )?;
        fs::rename(destination, &reservation.path)?;
        PrivateDirectory::open(&self.config.root.join("slots"))?.sync()?;
        slot_state::remove_staging(&self.staging(id))?;
        self.write_state(
            slot,
            &SlotState::Ready {
                inputs,
                reservation: reservation.clone(),
                directory: replacement,
                index_witness: index_witness.map(Box::new),
            },
        )
    }

    pub fn hold_for_mount(&self, path: &Path, id: ReservationId) -> Result<SlotMountGuard, SlotError> {
        let slot = self.slot_for_path(path).ok_or(SlotError::UnknownSlot)?;
        let lock = self.lock()?;
        match self.state(slot)? {
            SlotState::Ready {
                inputs,
                reservation,
                directory,
                index_witness,
            } if reservation.id == id => {
                let gate = self.slot_gate(slot)?;
                PrivateDirectory::open(path)?.require(directory)?;
                if index_witness.is_some() {
                    // A generation can be seeded only before its first mount, including across worker restart.
                    self.write_state(
                        slot,
                        &SlotState::Ready {
                            inputs,
                            reservation,
                            directory,
                            index_witness: None,
                        },
                    )?;
                }
                drop(lock);
                let index_witness = index_witness.filter(|witness| {
                    #[cfg(target_os = "macos")]
                    {
                        self.config.prepare_git_index
                            && trogon_sandbox_workspace_index::verify_checkout(path, witness).is_ok()
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        let _ = witness;
                        false
                    }
                });
                Ok(SlotMountGuard {
                    _gate: gate,
                    index_witness: index_witness.map(|witness| *witness),
                })
            }
            _ => Err(SlotError::ReservationMismatch),
        }
    }

    pub fn release(&self, id: ReservationId) -> Result<(), SlotError> {
        let retirement = {
            let _lock = self.lock()?;
            let mut found = None;
            for slot in self.slots() {
                let state = self.state(slot)?;
                if state.reservation_id() == Some(id) {
                    found = Some((slot, state));
                    break;
                }
            }
            match found {
                Some((slot, state)) => self.retire(slot, id, &state)?,
                None if self.released(id)? => return Ok(()),
                None => return Err(SlotError::ReservationNotFound),
            }
        };
        self.finish_retirement(retirement)
    }

    fn retire(&self, slot: u16, id: ReservationId, state: &SlotState) -> Result<Retirement, SlotError> {
        let gate = self.slot_gate(slot)?;
        let path = self.slot_directory(slot);
        let directory = self.check_directory(&path, state)?;
        // The VM host retains this inode's shared lock even if its worker exits.
        directory.try_lock()?;
        let identity = directory.identity();
        self.write_state(
            slot,
            &SlotState::Releasing {
                id,
                directory: identity,
            },
        )?;
        Ok(Retirement {
            slot,
            id,
            directory,
            _gate: gate,
        })
    }

    fn finish_retirement(&self, retirement: Retirement) -> Result<(), SlotError> {
        let Retirement {
            slot,
            id,
            directory,
            _gate,
        } = retirement;
        directory.clear()?;
        slot_state::remove_staging(&self.staging(id))?;
        let _lock = self.lock()?;
        slot_state::write(&self.released_path(id), &())?;
        self.write_state(
            slot,
            &SlotState::Free {
                directory: directory.identity(),
            },
        )
    }

    fn check_directory(&self, path: &Path, state: &SlotState) -> Result<PrivateDirectory, SlotError> {
        let directory = PrivateDirectory::open(path)?;
        if !state.check_directory(directory.identity()) {
            return Err(SlotError::DirectoryChanged(path.to_path_buf()));
        }
        Ok(directory)
    }

    fn lock(&self) -> Result<File, SlotError> {
        self.root.check_identity()?;
        let file = open_lock(&self.config.root.join("pool.lock"))?;
        FileExt::lock_exclusive(&file)?;
        self.root.check_identity()?;
        Ok(file)
    }

    fn slot_gate(&self, slot: u16) -> Result<File, SlotError> {
        let file = open_lock(&self.config.root.join("state").join(format!("slot-{slot:02}.lock")))?;
        nonblocking_lock(&file)?;
        Ok(file)
    }

    fn slots(&self) -> std::ops::RangeInclusive<u16> {
        1..=self.config.slot_count.get()
    }

    fn slot_for_path(&self, path: &Path) -> Option<u16> {
        self.slots()
            .find(|slot| self.slot_directory(*slot).as_os_str() == path.as_os_str())
    }

    fn slot_directory(&self, slot: u16) -> PathBuf {
        self.config.root.join("slots").join(format!("slot-{slot:02}"))
    }

    fn state_path(&self, slot: u16) -> PathBuf {
        self.config.root.join("state").join(format!("slot-{slot:02}.json"))
    }

    fn state(&self, slot: u16) -> Result<SlotState, SlotError> {
        slot_state::read(&self.state_path(slot))?.ok_or(SlotError::Uninitialized)
    }

    fn write_state(&self, slot: u16, state: &SlotState) -> Result<(), SlotError> {
        slot_state::write(&self.state_path(slot), state)
    }

    fn staging(&self, id: ReservationId) -> PathBuf {
        self.config.root.join("staging").join(id.to_string())
    }

    fn released_path(&self, id: ReservationId) -> PathBuf {
        self.config.root.join("released").join(id.to_string())
    }

    fn released(&self, id: ReservationId) -> Result<bool, SlotError> {
        Ok(slot_state::read::<()>(&self.released_path(id))?.is_some())
    }
}

fn check_root_path(path: &Path) -> Result<(), SlotError> {
    let parent = path.parent().ok_or(SlotError::InvalidRoot)?;
    if !path.is_absolute()
        || path.to_str().is_none()
        || parent.canonicalize()?.as_os_str() != parent.as_os_str()
        || path.file_name().is_none()
    {
        return Err(SlotError::InvalidRoot);
    }
    Ok(())
}
