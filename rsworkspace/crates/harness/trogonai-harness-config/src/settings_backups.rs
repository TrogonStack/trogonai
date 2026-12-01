//! What a saved copy of a settings file is called, and which copies are kept.
//!
//! Naming, ordering and fingerprinting are here, and so is what those answers
//! mean for a directory holding copies: which sequence number is free, whether
//! this damage has already been kept once, and which copies have fallen off the
//! end. Writing a copy belongs to the store, because only the store knows what
//! it is about to overwrite.

use std::cmp::Ordering;
use std::fmt::Write as _;
use std::time::SystemTime;

use sha2::{Digest, Sha256};
use trogonai_harness_host::private_state::{DurableError, HostFailureError, LeafName, PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{Clock, Entropy};
use trogonai_harness_types::Profile;

use crate::settings_validation::MAX_SETTINGS_BYTES;

mod constants;
pub use constants::NONCE_BYTES;
use constants::{ABSENT_PRIMARY, SEQUENCE_DIGITS, WRITE_CANNOT_FAIL};

/// What a fingerprint is.
pub type Fingerprint = [u8; 32];

/// Which kind of saved copy a name belongs to.
///
/// There are two of them and they are not interchangeable: one is what the file said before the runtime
/// changed it, the other is what the file said when the runtime could not read it at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CopyKind {
    /// What the file held before a change the runtime made.
    Backup,
    /// What the file held when the runtime could not read it.
    Corrupt,
}

impl CopyKind {
    /// Both kinds, for a caller that has to look at every copy.
    pub const ALL: [Self; 2] = [Self::Backup, Self::Corrupt];

    /// The word the name carries.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Backup => "backup",
            Self::Corrupt => "corrupt",
        }
    }

    /// What every copy of this kind is named after.
    #[must_use]
    pub const fn prefix(self) -> &'static str {
        match self {
            Self::Backup => "settings.json.backup.",
            Self::Corrupt => "settings.json.corrupt.",
        }
    }

    /// How many copies of this kind are kept.
    ///
    /// Fewer unreadable files are kept than good ones: the point of keeping one
    /// is to be able to look at what went wrong, and the third copy of the same
    /// damage says nothing the first did not.
    #[must_use]
    pub const fn keep_count(self) -> usize {
        match self {
            Self::Backup => 5,
            Self::Corrupt => 3,
        }
    }

    /// The kind a name belongs to, if it belongs to either.
    #[must_use]
    pub fn of(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| name.starts_with(kind.prefix()))
    }
}

/// There is no sequence number left above the ones already saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the saved copies of the settings file have used every sequence number")]
pub struct SequenceExhaustedError;

/// What to call a new copy.
///
/// The name holds when it was taken, what order it was taken in, and enough
/// chance that two runs saving at the same moment cannot pick the same name.
#[must_use]
pub fn copy_name(kind: CopyKind, taken: i64, sequence: u64, nonce: [u8; NONCE_BYTES]) -> String {
    let mut name = String::from(kind.prefix());
    write!(name, "{taken}-{sequence:0>16x}-").expect(WRITE_CANNOT_FAIL);
    name.push_str(&trogonai_harness_types::hex::encode(&nonce));
    name
}

/// The order a copy was saved in, when its name carries one.
#[must_use]
pub fn sequence_of(name: &str) -> Option<u64> {
    CopyKind::of(name)?;
    let first_dash = name.find('-')?;
    let start = first_dash + 1;
    let end = start + SEQUENCE_DIGITS;
    if name.as_bytes().get(end) != Some(&b'-') {
        return None;
    }
    let digits = name.get(start..end)?;
    if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(digits, 16).ok()
}

/// When a copy was saved, when its name carries that.
#[must_use]
pub fn taken_at(name: &str) -> Option<i64> {
    let suffix = &name[CopyKind::of(name)?.prefix().len()..];
    let digits = suffix.split('-').next().unwrap_or(suffix);
    if digits.is_empty() {
        return None;
    }
    digits.parse().ok()
}

/// Whether one copy was saved after another.
///
/// The sequence decides when both names carry one, because two copies saved in
/// the same millisecond have the same timestamp and only the sequence says which
/// came second. A name from before sequences existed loses to one that has a
/// sequence, falls back to its timestamp against another name like it, and to
/// the name itself when even that ties, so the order never depends on what the
/// directory happened to hand back first.
#[must_use]
pub fn newer_than(lhs: &str, rhs: &str) -> bool {
    match (sequence_of(lhs), sequence_of(rhs)) {
        (Some(left), Some(right)) if left != right => return left > right,
        (Some(_), None) => return true,
        (None, Some(_)) => return false,
        _ => {}
    }
    match (taken_at(lhs), taken_at(rhs)) {
        (Some(left), Some(right)) if left != right => return left > right,
        _ => {}
    }
    lhs > rhs
}

/// The order copies are considered in, newest first.
pub(crate) fn saved_order(lhs: &str, rhs: &str) -> Ordering {
    if newer_than(lhs, rhs) {
        return Ordering::Less;
    }
    if newer_than(rhs, lhs) {
        return Ordering::Greater;
    }
    Ordering::Equal
}

/// The sequence number the next copy takes.
///
/// It counts above every copy already saved, of either kind, because the
/// sequence is what orders a directory holding both.
///
/// # Errors
///
/// Returns [`SequenceExhaustedError`] when the copies already saved have reached the
/// last number there is.
pub fn next_sequence<'a>(saved: impl IntoIterator<Item = &'a str>) -> Result<u64, SequenceExhaustedError> {
    saved
        .into_iter()
        .filter_map(sequence_of)
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or(SequenceExhaustedError)
}

/// The copies of one kind that have fallen off the end, oldest last.
///
/// A name from before sequences existed is ordered and pruned like any other, so
/// long as it says when it was taken. A name that says nothing about when it was
/// taken is left alone: the runtime did not write it, and deleting a file the runtime does not
/// recognize from a directory the runtime does not own is not the runtime's to do.
#[must_use]
pub fn copies_to_prune<'a>(saved: impl IntoIterator<Item = &'a str>, kind: CopyKind) -> Vec<&'a str> {
    let mut names: Vec<&str> = saved
        .into_iter()
        .filter(|name| name.starts_with(kind.prefix()) && taken_at(name).is_some())
        .collect();
    names.sort_by(|lhs, rhs| saved_order(lhs, rhs));
    if names.len() <= kind.keep_count() {
        return Vec::new();
    }
    names.split_off(kind.keep_count())
}

/// What a settings file's contents amount to, for telling one file from another.
///
/// A file that is not there fingerprints as itself rather than as nothing, so
/// "the file was missing and is missing still" is not confused with "the file
/// was missing and somebody has written one".
#[must_use]
pub fn fingerprint(bytes: Option<&[u8]>) -> Fingerprint {
    Sha256::digest(bytes.unwrap_or(ABSENT_PRIMARY)).into()
}

/// The sequence number a new copy in this directory takes.
///
/// Every name in the directory is looked at, not just the ones of one kind: two
/// copies taken in the same millisecond are told apart by the sequence, and a
/// number already spent on a copy of the other kind is not free.
///
/// # Errors
///
/// Returns [`SequenceExhaustedError`] when the saved copies have used the last
/// number, and [`HostFailureError`] when the directory cannot be listed.
pub async fn next_sequence_in(dir: &dyn PrivateDirHandle) -> Result<u64, DirectoryError> {
    let names = dir.children().await?;
    Ok(next_sequence(names.iter().map(LeafName::as_str))?)
}

/// Whether a copy of this kind already holds exactly these bytes.
///
/// A name the runtime cannot open, cannot read, or that no longer names a lone file is passed over: it
/// is not a copy this answer can be built on, and it is not the runtime's to repair.
///
/// # Errors
///
/// Returns [`HostFailureError`] when the directory cannot be listed. A file inside it
/// that cannot be read is not a failure.
pub async fn holds_copy_with_fingerprint(
    dir: &dyn PrivateDirHandle,
    kind: CopyKind,
    bytes: &[u8],
) -> Result<bool, HostFailureError> {
    let expected = fingerprint(Some(bytes));
    for name in dir.children().await? {
        if !name.as_str().starts_with(kind.prefix()) {
            continue;
        }
        let Some(stat) = dir.stat_child(&name).await.ok().flatten() else {
            continue;
        };
        if !stat.is_lone_file() {
            continue;
        }
        let Ok(Some(file)) = dir.open_child_file(&name).await else {
            continue;
        };
        let Ok(saved) = file.read_all(MAX_SETTINGS_BYTES).await else {
            continue;
        };
        if fingerprint(Some(&saved)) == expected {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Deletes the copies of one kind that have fallen off the end.
///
/// Answers whether anything was deleted, because the names in a directory are
/// only durable once the directory itself is synced and the caller that changed
/// them owes that sync.
///
/// A copy that no longer names a lone file is left alone, and so is one the host
/// refuses to delete: pruning is housekeeping, and housekeeping that fails is
/// not a reason to fail the write it was making room for.
///
/// # Errors
///
/// Returns [`HostFailureError`] when the directory cannot be listed.
pub async fn prune_copies(dir: &dyn PrivateDirHandle, kind: CopyKind) -> Result<bool, HostFailureError> {
    let names = dir.children().await?;
    let doomed: Vec<LeafName> = copies_to_prune(names.iter().map(LeafName::as_str), kind)
        .into_iter()
        .filter_map(|name| LeafName::new(name).ok())
        .collect();
    let mut deleted = false;
    for name in doomed {
        let Some(stat) = dir.stat_child(&name).await.ok().flatten() else {
            continue;
        };
        if !stat.is_lone_file() {
            continue;
        }
        if dir.remove_child(&name).await.is_ok() {
            deleted = true;
        }
    }
    Ok(deleted)
}

/// Saves a copy of what the settings file held, and drops the ones past keeping.
///
/// The backups directory is opened, and created private if it is not there, off
/// the profile's durable home. An unreadable file is copied only once: a session
/// started ten times against the same damage leaves one copy of it and not ten,
/// while a backup is taken every time, because two edits an hour apart are two
/// different things to be able to go back to.
///
/// A prune that removed nothing costs no sync. Writing the copy syncs already.
///
/// # Errors
///
/// [`CopyError`] says which part gave up.
pub async fn save_copy(
    home: &PrivateStore,
    kind: CopyKind,
    bytes: &[u8],
    clock: &dyn Clock,
    entropy: &dyn Entropy,
) -> Result<(), CopyError> {
    let directory = LeafName::new(Profile::BACKUPS_DIR).expect("a static directory name");
    let backups = home.child(&directory).await?;
    let handle: &dyn PrivateDirHandle = backups.handle().as_ref();

    if matches!(kind, CopyKind::Corrupt) && holds_copy_with_fingerprint(handle, kind, bytes).await? {
        return Ok(());
    }

    let sequence = next_sequence_in(handle).await?;
    let mut nonce = [0_u8; NONCE_BYTES];
    entropy.fill(&mut nonce);
    let name = copy_name(kind, millis_since_epoch(clock), sequence, nonce);
    let name = LeafName::new(name).expect("a copy name holds no separator");

    backups.replace(&name, bytes).await?;

    if prune_copies(handle, kind).await? {
        handle.sync().await?;
    }
    Ok(())
}

fn millis_since_epoch(clock: &dyn Clock) -> i64 {
    let now = clock.now();
    match now.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(since) => i64::try_from(since.as_millis()).unwrap_or(i64::MAX),
        Err(before) => i64::try_from(before.duration().as_millis()).map_or(i64::MIN, |millis| -millis),
    }
}

/// Why a copy of the settings file was not saved.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CopyError {
    /// The directory or the copy in it could not be written.
    #[error(transparent)]
    Durable(#[from] DurableError),
    /// The directory could not be read.
    #[error(transparent)]
    Host(#[from] HostFailureError),
    /// Every sequence number is spent.
    #[error(transparent)]
    Exhausted(#[from] SequenceExhaustedError),
}

impl From<DirectoryError> for CopyError {
    fn from(error: DirectoryError) -> Self {
        match error {
            DirectoryError::Host(failure) => Self::Host(failure),
            DirectoryError::Exhausted(exhausted) => Self::Exhausted(exhausted),
        }
    }
}

/// Why a directory of saved copies could not answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DirectoryError {
    /// The directory could not be read.
    #[error(transparent)]
    Host(#[from] HostFailureError),
    /// Every sequence number has been used.
    #[error(transparent)]
    Exhausted(#[from] SequenceExhaustedError),
}

#[cfg(test)]
mod tests;
