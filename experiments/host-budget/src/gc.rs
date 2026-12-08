//! `host-budget gc`: delete the least recently built Cargo `target/` dirs until the
//! disk has room, never one that a live lease is working in.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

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

const SKIP: &[&str] = &[".git", "node_modules", ".jj"];

/// A dir is a Cargo target dir only if Cargo marked it; a folder that is merely named `target` is left alone.
fn is_cargo_target(dir: &Path) -> bool {
    dir.file_name().is_some_and(|n| n == "target")
        && (dir.join("CACHEDIR.TAG").is_file() || dir.join(".rustc_info.json").is_file())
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
            if ft.is_dir() && !SKIP.iter().any(|s| e.file_name() == *s) {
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
    let mut newest = path
        .metadata()
        .map_or(SystemTime::UNIX_EPOCH, |m| mtime(&m));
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

/// A shared lock on the directory that owns the build's work.
pub fn build_locks(cwd: &Path) -> std::io::Result<Vec<std::fs::File>> {
    let cwd = cwd.canonicalize()?;
    let file = std::fs::File::open(owner(&cwd))?;
    file.lock_shared()?;
    Ok(vec![file])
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
        limits.max_total_bytes.is_some_and(|m| total > m)
            || limits.min_free_bytes.is_some_and(|m| free < m)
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
mod tests {
    use super::*;
    use std::time::Duration;

    fn t(path: &str, gb: u64, age_days: u64) -> TargetDir {
        TargetDir {
            path: path.into(),
            bytes: gb << 30,
            last_build: SystemTime::UNIX_EPOCH
                + Duration::from_secs(1_000_000_000 - age_days * 86_400),
        }
    }

    #[test]
    fn deletes_oldest_first_until_under_the_cap() {
        let targets = vec![
            t("/w/a/target", 40, 1),
            t("/w/b/target", 40, 9),
            t("/w/c/target", 40, 5),
        ];
        let p = plan(
            targets,
            &[],
            0,
            &Limits {
                max_total_bytes: Some(50 << 30),
                min_free_bytes: None,
            },
        );
        let del: Vec<_> = p.delete.iter().map(|t| t.path.to_str().unwrap()).collect();
        assert_eq!(del, ["/w/b/target", "/w/c/target"]);
        assert_eq!(p.kept.len(), 1);
    }

    #[test]
    fn never_deletes_a_checkout_with_a_live_lease() {
        let dir = tempfile::tempdir().unwrap();
        for wt in ["old", "new"] {
            std::fs::create_dir_all(dir.path().join(wt).join(".git")).unwrap();
            std::fs::create_dir_all(dir.path().join(wt).join("target")).unwrap();
        }
        let busy = dir.path().join("old/crates/x");
        std::fs::create_dir_all(&busy).unwrap();
        let mut old = t("", 40, 30);
        old.path = dir.path().join("old/target");
        let mut new = t("", 40, 1);
        new.path = dir.path().join("new/target");
        let p = plan(
            vec![old.clone(), new.clone()],
            &[busy],
            0,
            &Limits {
                max_total_bytes: Some(0),
                min_free_bytes: None,
            },
        );
        assert_eq!(p.protected.len(), 1);
        assert!(p.protected[0].path.ends_with("old/target"));
        assert!(p.delete[0].path.ends_with("new/target"));
    }

    #[test]
    fn free_space_goal_stops_once_met() {
        let targets = vec![t("/w/a/target", 10, 3), t("/w/b/target", 10, 2)];
        let p = plan(
            targets,
            &[],
            5 << 30,
            &Limits {
                max_total_bytes: None,
                min_free_bytes: Some(12 << 30),
            },
        );
        assert_eq!(p.delete.len(), 1);
    }

    #[test]
    fn busy_checkout_after_planning_survives_apply() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join(".rustc_info.json"), "{}").unwrap();
        let plan = plan(
            vec![measure(target)],
            &[],
            0,
            &Limits {
                max_total_bytes: Some(0),
                min_free_bytes: Some(1),
            },
        );
        let target = &plan.delete[0].path;
        let locks = build_locks(dir.path()).unwrap();
        assert!(
            !delete_if_idle(target).unwrap(),
            "late build lost its target"
        );
        assert!(target.exists());
        drop(locks);
        assert!(delete_if_idle(target).unwrap());
    }

    fn cargo_target(dir: &Path) -> PathBuf {
        let target = dir.join("target");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join(".rustc_info.json"), "{}").unwrap();
        target
    }

    #[test]
    fn outside_cargo_and_git_a_build_does_not_lock_its_parents() {
        let dir = tempfile::tempdir().unwrap();
        let parent_target = cargo_target(dir.path());
        let cwd = dir.path().join("scratch/run");
        std::fs::create_dir_all(&cwd).unwrap();
        let locks = build_locks(&cwd).unwrap();
        assert!(
            delete_if_idle(&parent_target).unwrap(),
            "a build locked a directory above it"
        );
        drop(locks);
    }

    #[test]
    fn a_workspace_member_build_protects_the_workspace_target() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "[workspace]").unwrap();
        let target = cargo_target(dir.path());
        let member = dir.path().join("crates/x");
        std::fs::create_dir_all(&member).unwrap();
        std::fs::write(member.join("Cargo.toml"), "[package]").unwrap();
        let locks = build_locks(&member).unwrap();
        assert!(
            !delete_if_idle(&target).unwrap(),
            "deleted a workspace's live target"
        );
        drop(locks);
        assert!(delete_if_idle(&target).unwrap());
    }

    #[test]
    fn in_git_the_lock_covers_targets_anywhere_in_the_checkout() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let target = dir.path().join("rsworkspace/target");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join(".rustc_info.json"), "{}").unwrap();
        let cwd = dir.path().join("crates/x");
        std::fs::create_dir_all(&cwd).unwrap();
        let locks = build_locks(&cwd).unwrap();
        assert!(!delete_if_idle(&target).unwrap());
        drop(locks);
        assert!(delete_if_idle(&target).unwrap());
    }

    #[test]
    fn a_file_rebuilt_deep_in_a_target_makes_it_recent() {
        let dir = tempfile::tempdir().unwrap();
        let deps = dir.path().join("target/debug/deps");
        std::fs::create_dir_all(&deps).unwrap();
        let out = deps.join("libfoo.rlib");
        std::fs::write(&out, b"old").unwrap();
        let old = SystemTime::now() - Duration::from_secs(86_400);
        for p in [
            dir.path().join("target"),
            dir.path().join("target/debug"),
            deps.clone(),
        ] {
            std::fs::File::open(&p).unwrap().set_modified(old).unwrap();
        }
        // Rewriting an existing output leaves every directory mtime alone.
        std::fs::write(&out, b"new").unwrap();
        let t = measure(dir.path().join("target"));
        assert!(t.last_build > old + Duration::from_secs(3600));
        assert_eq!(t.bytes, 3);
    }

    #[test]
    fn finds_only_cargo_marked_target_dirs() {
        let d = tempfile::tempdir().unwrap();
        let real = d.path().join("wt1/rsworkspace/target");
        std::fs::create_dir_all(real.join("debug")).unwrap();
        std::fs::write(
            real.join("CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55",
        )
        .unwrap();
        std::fs::create_dir_all(d.path().join("wt2/target")).unwrap(); // not Cargo's
        std::fs::create_dir_all(d.path().join("wt3/node_modules/x/target")).unwrap();
        assert_eq!(find_targets(d.path(), 4), vec![real]);
    }
}
