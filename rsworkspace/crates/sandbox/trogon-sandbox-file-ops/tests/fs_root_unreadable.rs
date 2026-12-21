#![cfg(unix)]

use std::error::Error;
use std::fs;
use std::os::unix::fs::PermissionsExt;

use tempfile::TempDir;
use trogon_sandbox_contract::{
    FileCaseSensitivity, FileContentHashing, FileOp, FileOpErrorKind, FileOpResponse, FileRecursion, FileSearchSyntax,
};
use trogon_sandbox_file_ops::{FileOpError, FsRoot};

type TestResult = Result<(), Box<dyn Error>>;

fn search_for(pattern: &str) -> FileOp {
    FileOp::Search {
        path: String::new(),
        glob: None,
        pattern: Some(pattern.into()),
        regex: FileSearchSyntax::Literal,
        case_insensitive: FileCaseSensitivity::Sensitive,
        max_results: None,
        max_file_bytes: None,
    }
}

/// A tree with one readable file and one locked file, or `None` when the process can read the
/// locked file anyway (running as root), which makes the scenario impossible to set up.
fn tree_with_locked_file() -> Result<Option<(TempDir, FsRoot)>, Box<dyn Error>> {
    let dir = TempDir::new()?;
    let fs_root = FsRoot::new(dir.path(), None)?;
    fs::write(dir.path().join("ok.txt"), "x\n")?;
    fs::write(dir.path().join("locked.txt"), "x\n")?;
    std::os::unix::fs::symlink("ok.txt", dir.path().join("link.txt"))?;
    fs::set_permissions(dir.path().join("locked.txt"), fs::Permissions::from_mode(0o000))?;
    if fs::read(dir.path().join("locked.txt")).is_ok() {
        return Ok(None);
    }
    Ok(Some((dir, fs_root)))
}

fn unlock(dir: &TempDir) -> TestResult {
    fs::set_permissions(dir.path().join("locked.txt"), fs::Permissions::from_mode(0o644))?;
    Ok(())
}

#[test]
fn search_reports_unreadable_files_as_skipped_and_not_scanned() -> TestResult {
    let Some((dir, fs_root)) = tree_with_locked_file()? else {
        return Ok(());
    };
    let reply = fs_root.execute(&search_for("x"));
    unlock(&dir)?;
    let FileOpResponse::SearchResults {
        matches,
        skipped,
        files_scanned,
        ..
    } = reply
    else {
        return Err(format!("expected results, got {reply:?}").into());
    };
    assert_eq!(matches.iter().map(|m| m.path.as_str()).collect::<Vec<_>>(), ["ok.txt"]);
    assert_eq!(files_scanned, 1);
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].path, "locked.txt");
    assert_eq!(skipped[0].kind, FileOpErrorKind::PermissionDenied);
    Ok(())
}

#[test]
fn manifest_with_hashing_fails_naming_the_unreadable_file() -> TestResult {
    let Some((dir, fs_root)) = tree_with_locked_file()? else {
        return Ok(());
    };
    let metadata_only = fs_root.manifest("", FileRecursion::Flat, FileContentHashing::Metadata);
    let hashed = fs_root.manifest("", FileRecursion::Flat, FileContentHashing::Content);
    unlock(&dir)?;
    assert!(metadata_only?.get("/locked.txt").is_some());
    match hashed {
        Err(FileOpError::Failed { kind, message }) => {
            assert_eq!(kind, FileOpErrorKind::PermissionDenied);
            assert!(message.contains("/locked.txt"), "{message}");
        }
        other => return Err(format!("expected a typed hashing failure, got {other:?}").into()),
    }
    Ok(())
}
