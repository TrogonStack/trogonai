use std::fs::{self, File, FileTimes};
use std::io;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use trogon_std::env::{EnumerateEnv, SystemEnv};

use super::{IndexPreparationError, seed_index, witness_checkout};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn git(path: &Path, args: &[&str]) -> Result<Vec<u8>, io::Error> {
    let mut command = Command::new("git");
    for (key, _) in SystemEnv.vars_os() {
        if key.as_encoded_bytes().starts_with(b"GIT_") {
            command.env_remove(key);
        }
    }
    let output = command
        .current_dir(path)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "core.fsmonitor=false", "-c", "index.version=2"])
        .args(args)
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(String::from_utf8_lossy(&output.stderr).into_owned()));
    }
    Ok(output.stdout)
}

fn checkout() -> Result<tempfile::TempDir, io::Error> {
    let temp = tempfile::tempdir()?;
    git(temp.path(), &["init", "--template=", "--object-format=sha1"])?;
    let path = temp.path().join("tracked file");
    fs::write(&path, b"base")?;
    let file = File::options().write(true).open(path)?;
    file.set_times(FileTimes::new().set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(10)))?;
    git(temp.path(), &["add", "--", "tracked file"])?;
    Ok(temp)
}

#[test]
fn publishes_stat_data_with_unchanged_git_identity() -> TestResult {
    let temp = checkout()?;
    let path = temp.path();
    let original = git(path, &["ls-files", "--stage", "-z"])?;
    let index_before = fs::read(path.join(".git/index"))?;
    fs::write(path.join("replacement"), b"base")?;
    fs::rename(path.join("replacement"), path.join("tracked file"))?;
    let witness = witness_checkout(path)?;
    seed_index(path, &witness)?;
    assert_ne!(fs::read(path.join(".git/index"))?, index_before);
    assert_eq!(git(path, &["ls-files", "--stage", "-z"])?, original);
    assert!(!path.join(".git/index.lock").exists());
    assert!(!path.join(".git/index.lock-clock").exists());
    Ok(())
}

#[test]
fn a_changed_index_preserves_existing_bytes_and_foreign_locks() -> TestResult {
    let temp = checkout()?;
    let path = temp.path();
    let witness = witness_checkout(path)?;
    git(path, &["update-index", "--assume-unchanged", "--", "tracked file"])?;
    let index = path.join(".git/index");
    let changed = fs::read(&index)?;
    assert!(matches!(
        seed_index(path, &witness),
        Err(IndexPreparationError::Changed)
    ));
    assert_eq!(fs::read(index)?, changed);
    assert!(matches!(
        witness_checkout(path),
        Err(IndexPreparationError::Unsupported)
    ));
    let lock = path.join(".git/index.lock");
    fs::write(&lock, b"other writer")?;
    assert!(seed_index(path, &witness).is_err());
    assert_eq!(fs::read(lock)?, b"other writer");
    Ok(())
}

#[test]
fn a_same_size_write_with_restored_mtime_leaves_the_original_index() -> TestResult {
    let temp = checkout()?;
    let path = temp.path();
    let witness = witness_checkout(path)?;
    let index = path.join(".git/index");
    let original = fs::read(&index)?;
    let tracked = path.join("tracked file");
    let mtime = fs::metadata(&tracked)?.modified()?;
    fs::write(&tracked, b"edit")?;
    File::options()
        .write(true)
        .open(tracked)?
        .set_times(FileTimes::new().set_modified(mtime))?;
    let result = seed_index(path, &witness);
    assert!(matches!(result, Err(IndexPreparationError::Changed)), "{result:?}");
    assert_eq!(fs::read(index)?, original);
    Ok(())
}
