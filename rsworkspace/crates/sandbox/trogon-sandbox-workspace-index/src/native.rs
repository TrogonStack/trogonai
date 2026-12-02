use std::fs::File;
use std::io::{self, Read as _, Write as _};
use std::os::unix::fs::{FileExt as _, MetadataExt as _};
use std::path::Path;
use std::time::{Duration, Instant};

use git2::{Index, IndexEntry, IndexTime};
use rustix::fs::{self, AtFlags, FileType, Mode, OFlags};
use sha2::{Digest as _, Sha256};

use crate::{FileStat, IndexWitness, TrackedFile};

mod index_format;

const MAX_INDEX_BYTES: usize = 256 * 1024;
const MAX_TRACKED_FILES: usize = 4096;
const GIT_INDEX: &str = "index";
const GIT_INDEX_LOCK: &str = "index.lock";
const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
const METADATA_FILE: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);

#[derive(Debug, thiserror::Error)]
pub enum IndexPreparationError {
    #[error("Git index layout or tracked path is unsupported")]
    Unsupported,
    #[error("workspace changed during index preparation")]
    Changed,
    #[error("workspace filesystem clock did not advance")]
    Clock,
    #[error("workspace filesystem operation failed")]
    Io(#[from] io::Error),
    #[error("Git could not parse or write the staged index")]
    Git(#[from] git2::Error),
}

impl From<rustix::io::Errno> for IndexPreparationError {
    fn from(error: rustix::io::Errno) -> Self {
        Self::Io(error.into())
    }
}

type Result<T> = std::result::Result<T, IndexPreparationError>;

/// Receives a template held exclusively by the slot service immediately after checkout.
pub fn witness_checkout(path: &Path) -> Result<IndexWitness> {
    let repo = Workspace::open(path)?;
    let raw = repo.index_bytes()?;
    let staged = stage_index(&raw)?;
    let index = Index::open(staged.path())?;
    let files = index
        .iter()
        .map(|entry| {
            let path = validate_entry(&entry)?;
            let stat = repo.file_stat(path)?;
            if (entry.mode == 0o100755) != (stat.mode & 0o100 != 0) {
                return Err(IndexPreparationError::Unsupported);
            }
            Ok(TrackedFile {
                path: path.to_owned(),
                stat,
            })
        })
        .collect::<Result<_>>()?;
    Ok(IndexWitness {
        index_sha256: digest(&raw),
        files,
    })
}

/// Only call after an atomic native clone of the same private template.
pub fn witness_clone(template: &Path, clone: &Path, before: &IndexWitness) -> Result<IndexWitness> {
    verify_checkout(template, before)?;
    let repo = Workspace::open(clone)?;
    repo.verify_index(before)?;
    let files = before
        .files
        .iter()
        .map(|file| {
            let stat = repo.file_stat(&file.path)?;
            if stat.version() != file.stat.version() {
                return Err(IndexPreparationError::Changed);
            }
            Ok(TrackedFile {
                path: file.path.clone(),
                stat,
            })
        })
        .collect::<Result<_>>()?;
    Ok(IndexWitness {
        index_sha256: before.index_sha256,
        files,
    })
}

/// Confirms an exact generation still has the original host metadata and index.
pub fn verify_checkout(path: &Path, witness: &IndexWitness) -> Result<()> {
    let repo = Workspace::open(path)?;
    repo.verify_index(witness)?;
    for file in &witness.files {
        if repo.file_stat(&file.path)? != file.stat {
            return Err(IndexPreparationError::Changed);
        }
    }
    Ok(())
}

/// Publishes guest stat data only while the caller holds the checkout private.
pub fn seed_index(path: &Path, witness: &IndexWitness) -> Result<()> {
    let repo = Workspace::open(path)?;
    let mut lock = PrivateFile::create(&repo.git, GIT_INDEX_LOCK)?;
    let raw = repo.verify_index(witness)?;
    let staged = stage_index(&raw)?;
    let mut index = Index::open(staged.path())?;
    if index.len() != witness.files.len() {
        return Err(IndexPreparationError::Changed);
    }
    let entries = index.iter().collect::<Vec<_>>();
    let mut guest = Vec::with_capacity(entries.len());
    for (mut entry, file) in index.iter().collect::<Vec<_>>().into_iter().zip(&witness.files) {
        let path = validate_entry(&entry)?;
        if path != file.path {
            return Err(IndexPreparationError::Changed);
        }
        let stat = repo.file_stat(path)?;
        if stat.version() != file.stat.version() || (stat.ctime, stat.ctime_ns) != (file.stat.ctime, file.stat.ctime_ns)
        {
            return Err(IndexPreparationError::Changed);
        }
        stat.apply(&mut entry)?;
        index.add(&entry)?;
        guest.push(stat);
    }
    index.write()?;
    let verified = Index::open(staged.path())?;
    if verified.len() != entries.len()
        || !verified.iter().zip(&entries).all(|(a, b)| {
            a.path == b.path
                && a.mode == b.mode
                && a.id == b.id
                && a.flags == b.flags
                && a.flags_extended == b.flags_extended
        })
    {
        return Err(IndexPreparationError::Changed);
    }
    lock.file.write_all(&std::fs::read(staged.path())?)?;
    repo.preserve_index_permissions(&lock.file)?;
    lock.file.sync_all()?;

    // VirtioFS reports the host's ctime, which can be ahead of guest wall time.
    let newest = guest
        .iter()
        .map(|stat| stat.ctime)
        .max()
        .ok_or(IndexPreparationError::Unsupported)?;
    publication_barrier(&repo.git, newest)?;
    if !repo.same_repository(&Workspace::open(path)?)? {
        return Err(IndexPreparationError::Changed);
    }
    repo.verify_index(witness)?;
    for (file, stamp) in witness.files.iter().zip(guest) {
        if repo.file_stat(&file.path)? != stamp {
            return Err(IndexPreparationError::Changed);
        }
    }
    lock.publish_index()
}

fn publication_barrier(git: &File, newest_ctime: i64) -> Result<()> {
    let marker = PrivateFile::create(git, "index.lock-clock")?;
    let started = Instant::now();
    let ceiling = marker.file.metadata()?.ctime().max(newest_ctime);
    for byte in (0_u8..=u8::MAX).cycle() {
        marker.file.write_all_at(&[byte], 0)?;
        if marker.file.metadata()?.ctime() > ceiling {
            return Ok(());
        }
        if started.elapsed() >= Duration::from_secs(3) {
            return Err(IndexPreparationError::Clock);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(IndexPreparationError::Clock)
}

fn stage_index(raw: &[u8]) -> Result<tempfile::NamedTempFile> {
    index_format::validate(raw)?;
    let mut staged = tempfile::NamedTempFile::new()?;
    staged.write_all(raw)?;
    Ok(staged)
}

fn validate_entry(entry: &IndexEntry) -> Result<&str> {
    if !matches!(entry.mode, 0o100644 | 0o100755) || entry.flags & 0xf000 != 0 || entry.flags_extended != 0 {
        return Err(IndexPreparationError::Unsupported);
    }
    let path = std::str::from_utf8(&entry.path).map_err(|_| IndexPreparationError::Unsupported)?;
    if path.len() > 1024
        || path
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git") || part.contains('\0'))
    {
        return Err(IndexPreparationError::Unsupported);
    }
    Ok(path)
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

struct Workspace {
    root: File,
    git: File,
}

impl Workspace {
    fn open(path: &Path) -> Result<Self> {
        let root = File::from(fs::open(path, DIRECTORY, Mode::empty())?);
        let git = File::from(fs::openat(&root, ".git", DIRECTORY, Mode::empty())?);
        Ok(Self { root, git })
    }

    fn same_repository(&self, other: &Self) -> Result<bool> {
        Ok(identity(&self.root)? == identity(&other.root)? && identity(&self.git)? == identity(&other.git)?)
    }

    fn index_bytes(&self) -> Result<Vec<u8>> {
        let file = self.open_index()?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.len() > MAX_INDEX_BYTES as u64 {
            return Err(IndexPreparationError::Unsupported);
        }
        let mut raw = Vec::new();
        file.take((MAX_INDEX_BYTES + 1) as u64).read_to_end(&mut raw)?;
        if raw.len() > MAX_INDEX_BYTES {
            return Err(IndexPreparationError::Unsupported);
        }
        Ok(raw)
    }

    fn open_index(&self) -> Result<File> {
        Ok(File::from(fs::openat(
            &self.git,
            GIT_INDEX,
            METADATA_FILE,
            Mode::empty(),
        )?))
    }

    fn preserve_index_permissions(&self, candidate: &File) -> Result<()> {
        let original = self.open_index()?.metadata()?;
        let new = candidate.metadata()?;
        if original.nlink() != 1
            || original.uid() != new.uid()
            || original.gid() != new.gid()
            || original.mode() & 0o7000 != 0
        {
            return Err(IndexPreparationError::Unsupported);
        }
        fs::fchmod(candidate, Mode::from_bits_truncate(original.mode() as _))?;
        Ok(())
    }

    fn verify_index(&self, witness: &IndexWitness) -> Result<Vec<u8>> {
        let raw = self.index_bytes()?;
        if digest(&raw) != witness.index_sha256 {
            return Err(IndexPreparationError::Changed);
        }
        Ok(raw)
    }

    fn file_stat(&self, path: &str) -> Result<FileStat> {
        let mut parts = path.split('/').peekable();
        let mut parent = self.root.try_clone()?;
        while let Some(part) = parts.next() {
            if parts.peek().is_some() {
                parent = File::from(fs::openat(&parent, part, DIRECTORY, Mode::empty())?);
                continue;
            }
            let stat = fs::statat(&parent, part, AtFlags::SYMLINK_NOFOLLOW)?;
            if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile || stat.st_nlink != 1 {
                return Err(IndexPreparationError::Unsupported);
            }
            return Ok(FileStat {
                device: stat.st_dev as u64,
                inode: stat.st_ino,
                uid: stat.st_uid,
                gid: stat.st_gid,
                mode: u32::from(stat.st_mode),
                size: u32::try_from(stat.st_size).map_err(|_| IndexPreparationError::Unsupported)?,
                mtime: stat.st_mtime,
                mtime_ns: u32::try_from(stat.st_mtime_nsec).map_err(|_| IndexPreparationError::Unsupported)?,
                ctime: stat.st_ctime,
                ctime_ns: u32::try_from(stat.st_ctime_nsec).map_err(|_| IndexPreparationError::Unsupported)?,
            });
        }
        Err(IndexPreparationError::Unsupported)
    }
}

impl FileStat {
    fn version(self) -> (u32, u32, i64, u32) {
        (self.mode, self.size, self.mtime, self.mtime_ns)
    }

    fn apply(self, entry: &mut IndexEntry) -> Result<()> {
        entry.dev = self.device as u32;
        entry.ino = self.inode as u32;
        entry.uid = self.uid;
        entry.gid = self.gid;
        entry.file_size = self.size;
        let ctime = i32::try_from(self.ctime).map_err(|_| IndexPreparationError::Unsupported)?;
        let mtime = i32::try_from(self.mtime).map_err(|_| IndexPreparationError::Unsupported)?;
        entry.ctime = IndexTime::new(ctime, self.ctime_ns);
        entry.mtime = IndexTime::new(mtime, self.mtime_ns);
        Ok(())
    }
}

fn identity(file: &File) -> Result<(u64, u64)> {
    let stat = file.metadata()?;
    Ok((stat.dev(), stat.ino()))
}

struct PrivateFile<'a> {
    directory: &'a File,
    name: &'static str,
    file: File,
    cleanup: bool,
}

impl Drop for PrivateFile<'_> {
    fn drop(&mut self) {
        if self.cleanup && self.is_current().unwrap_or(false) {
            let _ = fs::unlinkat(self.directory, self.name, AtFlags::empty());
        }
    }
}

impl<'a> PrivateFile<'a> {
    fn create(directory: &'a File, name: &'static str) -> Result<Self> {
        let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let file = File::from(fs::openat(directory, name, flags, Mode::RUSR | Mode::WUSR)?);
        Ok(Self {
            directory,
            name,
            file,
            cleanup: true,
        })
    }

    fn is_current(&self) -> Result<bool> {
        let stat = fs::statat(self.directory, self.name, AtFlags::SYMLINK_NOFOLLOW)?;
        Ok((stat.st_dev as u64, stat.st_ino) == identity(&self.file)?)
    }

    fn publish_index(mut self) -> Result<()> {
        if !self.is_current()? {
            return Err(IndexPreparationError::Changed);
        }
        fs::renameat(self.directory, self.name, self.directory, GIT_INDEX)?;
        self.cleanup = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
