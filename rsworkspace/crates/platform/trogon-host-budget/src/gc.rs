//! `host-budget gc`: delete the least recently built Cargo `target/` dirs until the
//! disk has room, never one that a live lease is working in.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::constants;

#[derive(Debug, Clone)]
pub struct TargetDir {
    pub path: PathBuf,
    pub bytes: u64,
    pub last_build: SystemTime,
}

#[derive(Debug, Default)]
pub struct Plan {
    pub delete: Vec<TargetDir>,
    pub protected: Vec<TargetDir>,
    pub kept: Vec<TargetDir>,
}

pub struct Limits {
    pub max_total_bytes: Option<u64>,
    pub min_free_bytes: Option<u64>,
}

/// A dir is a Cargo target dir only if Cargo marked it; a folder that is merely named `target` is left alone.
fn is_cargo_target(dir: &Path) -> bool {
    dir.file_name().is_some_and(|n| n == "target") && holds_cargo_build(dir)
}

/// Whether Cargo has built into `dir`, whatever it is named.
pub fn holds_cargo_build(dir: &Path) -> bool {
    dir.join("CACHEDIR.TAG").is_file() || dir.join(".rustc_info.json").is_file()
}

pub fn find_targets(root: &Path, max_depth: usize) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        if is_cargo_target(&dir) {
            found.push(dir);
            continue;
        }
        if depth >= max_depth {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() && !constants::GC_SKIP_DIRS.iter().any(|s| e.file_name() == *s) {
                stack.push((e.path(), depth + 1));
            }
        }
    }
    found
}

/// Total bytes and the newest mtime anywhere in the tree. The newest file is the last
/// build: Cargo rewrites outputs deep inside (`debug/deps`, `.fingerprint`), and
/// rewriting a file does not change its parent directories' mtimes.
pub fn measure(path: PathBuf) -> TargetDir {
    let mut bytes = 0;
    let mut newest = path.metadata().map_or(SystemTime::UNIX_EPOCH, |m| mtime(&m));
    let mut stack = vec![path.clone()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            // DirEntry::metadata does not follow symlinks, so a link counts as itself.
            let Ok(meta) = e.metadata() else { continue };
            newest = newest.max(mtime(&meta));
            if meta.is_dir() {
                stack.push(e.path());
            } else {
                bytes += meta.len();
            }
        }
    }
    TargetDir {
        bytes,
        last_build: newest,
        path,
    }
}

fn mtime(meta: &std::fs::Metadata) -> SystemTime {
    meta.modified().unwrap_or(SystemTime::UNIX_EPOCH)
}

/// The directory that owns work in `dir`: the Git checkout root, else the highest
/// ancestor with a `Cargo.toml` (a member builds into its workspace's target), else
/// `dir` itself. Builds and target dirs use this one rule, so a build's lock and the
/// lock GC takes to delete a target always name the same directory.
fn owner(dir: &Path) -> &Path {
    if let Some(root) = dir.ancestors().find(|d| d.join(".git").exists()) {
        return root;
    }
    dir.ancestors()
        .filter(|d| d.join("Cargo.toml").is_file())
        .last()
        .unwrap_or(dir)
}

fn owner_of_target(target: &Path) -> &Path {
    owner(target.parent().unwrap_or(target))
}

/// A shared lock on the directory that owns each of a lease's
/// [work dirs](crate::ledger::Request::work_dirs). The first, where the build runs,
/// must exist; a later one that does not exist yet holds nothing to delete.
pub fn build_locks(work_dirs: &[PathBuf]) -> std::io::Result<Vec<std::fs::File>> {
    let Some((first, rest)) = work_dirs.split_first() else {
        return Ok(Vec::new());
    };
    let mut owners = vec![owner(&first.canonicalize()?).to_owned()];
    for dir in rest.iter().filter_map(|d| d.canonicalize().ok()) {
        let o = owner(&dir).to_owned();
        if !owners.contains(&o) {
            owners.push(o);
        }
    }
    owners
        .iter()
        .map(|o| {
            let file = std::fs::File::open(o)?;
            file.lock_shared()?;
            Ok(file)
        })
        .collect()
}

/// Active or queued builds can hold the shared checkout lock even after GC's snapshot.
pub fn delete_if_idle(target: &Path) -> std::io::Result<bool> {
    let file = std::fs::File::open(owner_of_target(target))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Ok(false),
        Err(std::fs::TryLockError::Error(err)) => return Err(err),
    }
    if !is_cargo_target(target) {
        return Ok(false);
    }
    std::fs::remove_dir_all(target)?;
    Ok(true)
}

/// A target dir is protected when a lease runs anywhere inside the checkout that owns it.
fn in_use(target: &Path, busy: &[PathBuf]) -> bool {
    let owner = owner_of_target(target);
    busy.iter().any(|cwd| self::owner(cwd) == owner)
}

/// Lease cwds and target paths are compared as real paths, so `/tmp` vs `/private/tmp`
/// or a symlinked root cannot hide a busy checkout.
fn real(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

pub fn plan(mut targets: Vec<TargetDir>, busy: &[PathBuf], free_now: u64, limits: &Limits) -> Plan {
    let busy: Vec<PathBuf> = busy.iter().map(|p| real(p)).collect();
    targets.iter_mut().for_each(|t| t.path = real(&t.path));
    targets.sort_by_key(|t| t.last_build);
    let mut total: u64 = targets.iter().map(|t| t.bytes).sum();
    let mut free = free_now;
    let over = |total: u64, free: u64| {
        limits.max_total_bytes.is_some_and(|m| total > m) || limits.min_free_bytes.is_some_and(|m| free < m)
    };
    let mut p = Plan::default();
    for t in targets {
        if in_use(&t.path, &busy) {
            p.protected.push(t);
        } else if over(total, free) {
            total -= t.bytes;
            free += t.bytes;
            p.delete.push(t);
        } else {
            p.kept.push(t);
        }
    }
    p
}

#[cfg(test)]
mod tests;
