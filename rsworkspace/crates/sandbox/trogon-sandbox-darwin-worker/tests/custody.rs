use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};
use trogon_sandbox_contract::{DarwinSnapshotId, LeaseId, TenantId, WorkerId};
use trogon_sandbox_darwin_runtime::digest_boot_file;

fn record(root: &Path, tenant: &str, worker: &str) -> Result<String> {
    let tenant = TenantId::new(tenant)?;
    let worker = WorkerId::new(worker)?;
    let lease = LeaseId::new("fixture-lease");
    let input = tempfile::NamedTempFile::new()?;
    fs::write(input.path(), serde_json::to_vec(&(&tenant, &lease, "capture"))?)?;
    let disk_id = digest_boot_file(input.path())?.hex().to_owned();
    let key = format!("{}{disk_id}", DarwinSnapshotId::worker_prefix(&worker));
    let reference = format!("{key}.0123456789abcdef01234567");
    let directory = root.join("darwin-guests/cold-snapshots").join(&key);
    fs::DirBuilder::new().mode(0o700).create(&directory)?;
    fs::write(directory.join("root.img"), b"snapshot")?;
    fs::set_permissions(directory.join("root.img"), fs::Permissions::from_mode(0o400))?;
    fs::write(
        directory.join("receipt.json"),
        serde_json::to_vec(&json!({
            "format":"darwin-cold-disk-v2",
            "capture":{"tenant":tenant,"worker":worker,"lease":lease,"compatibility":"fixture-boot","id":key,"disk_id":disk_id},
            "receipt":{"reference":{"provider":"darwin_vm","id":reference,"expires_at":null},"bytes":8}
        }))?,
    )?;
    fs::set_permissions(directory.join("receipt.json"), fs::Permissions::from_mode(0o400))?;
    Ok(reference)
}

fn state() -> Result<tempfile::TempDir> {
    let root = tempfile::tempdir()?;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(root.path().join("darwin-guests"))?;
    fs::DirBuilder::new()
        .mode(0o700)
        .create(root.path().join("darwin-guests/cold-snapshots"))?;
    fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(root.path().join("darwin-guests/worker.lock"))?;
    Ok(root)
}

async fn inspect(root: &Path) -> Result<std::process::Output> {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_trogon-sandbox-darwin-worker"));
    command
        .kill_on_drop(true)
        .args(["custody", "inspect", "--state-dir"])
        .arg(root)
        .args(["--tenant", "owner", "--worker-id", "worker"])
        .env("TROGON_SANDBOX_DARWIN_MANIFEST", root.join("must-not-read-manifest"))
        .env("TROGON_SANDBOX_DARWIN_STATE_DIR", root)
        .env("TROGON_SANDBOX_NATS_URL", "invalid-unused-nats-address");
    Ok(tokio::time::timeout(Duration::from_secs(10), command.output()).await??)
}

#[derive(Debug, Eq, PartialEq)]
struct StoredEntry {
    path: PathBuf,
    mode: u32,
    length: u64,
    modified: SystemTime,
    bytes: Option<Vec<u8>>,
}
fn tree(root: &Path) -> Result<Vec<StoredEntry>> {
    fn visit(root: &Path, path: &Path, result: &mut Vec<StoredEntry>) -> Result<()> {
        let metadata = path.symlink_metadata()?;
        result.push(StoredEntry {
            path: path.strip_prefix(root)?.to_owned(),
            mode: metadata.permissions().mode(),
            length: metadata.len(),
            modified: metadata.modified()?,
            bytes: metadata.is_file().then(|| fs::read(path)).transpose()?,
        });
        if metadata.is_dir() {
            for entry in fs::read_dir(path)? {
                visit(root, &entry?.path(), result)?;
            }
        }
        Ok(())
    }
    let mut result = Vec::new();
    visit(root, root, &mut result)?;
    result.sort_by(|left, right| left.path.cmp(&right.path));
    Ok(result)
}

#[tokio::test]
async fn custody_inspection_routes_before_service_startup_and_preserves_existing_state() -> Result<()> {
    let root = state()?;
    let expected = record(root.path(), "owner", "worker")?;
    record(root.path(), "foreign", "worker")?;
    record(root.path(), "owner", "foreign-worker")?;
    let before = tree(root.path())?;
    let output = inspect(root.path()).await?;
    ensure!(
        output.status.success(),
        "offline custody inspection failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Vec<Value> = serde_json::from_slice(&output.stdout)?;
    ensure!(report.len() == 1 && report[0]["tenant"] == "owner" && report[0]["worker"] == "worker");
    ensure!(report[0]["receipt"]["reference"]["id"] == expected && report[0]["delivery"] == "unknown");
    ensure!(
        tree(root.path())? == before,
        "offline inspection changed state, permissions or mtimes"
    );
    Ok(())
}

#[tokio::test]
async fn custody_inspection_refuses_missing_state_without_creating_anything() -> Result<()> {
    let root = tempfile::tempdir()?;
    let missing = root.path().join("missing");
    let before = tree(root.path())?;
    let output = inspect(&missing).await?;
    ensure!(!output.status.success() && output.stdout.is_empty());
    ensure!(!missing.exists() && tree(root.path())? == before);
    Ok(())
}
