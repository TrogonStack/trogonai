use super::*;
use crate::adapter::FirecrackerProvider;
use crate::config::{BaseRootfs, FirecrackerBinary, FirecrackerConfig, KernelImage, MemoryMib, StateDir, VcpuCount};
use crate::process::DirectLauncher;
use crate::snapshot::{LocalSnapshot, RestoreMachine, SnapshotMetadata};
use trogon_std::env::{ReadEnv, SystemEnv};

const CUT_ENV: &str = "TROGON_TEST_CHECKPOINT_EXIT_AT";
const WRITER_EXIT: i32 = 73;

async fn write_until_cut(dir: &Path, cut: &str) -> anyhow::Result<()> {
    let stop_at = |step: &str| {
        if cut == step {
            // Exit the writer without dropping its store or other Rust values.
            std::process::exit(WRITER_EXIT);
        }
    };
    let store = store(dir, 2)?;
    let staged = store.stage().await?;
    stop_at("staged");
    tokio::fs::write(staged.files().vm_state(), b"new-state").await?;
    stop_at("state-written");
    tokio::fs::write(staged.files().memory(), vec![1; 512 * 1024]).await?;
    stop_at("partial-memory");
    let mut memory = std::fs::OpenOptions::new().append(true).open(staged.files().memory())?;
    std::io::Write::write_all(&mut memory, &vec![1; 512 * 1024])?;
    drop(memory);
    tokio::fs::write(staged.files().rootfs(), b"new-rootfs").await?;
    let mut metadata = SnapshotMetadata::new(MemoryMib::new(1)?, VcpuCount::new(2)?);
    metadata.rootfs_bytes = Some(10);
    tokio::fs::write(staged.files().metadata(), serde_json::to_vec(&metadata)?).await?;
    stop_at("before-commit");
    store.commit(staged).await?;
    stop_at("after-commit");
    anyhow::bail!("unknown checkpoint writer cut {cut}")
}

fn worker_config(root: &Path) -> FirecrackerConfig {
    FirecrackerConfig::new(
        FirecrackerBinary::new("unused"),
        KernelImage::new(root.join("kernel")),
        BaseRootfs::new(root.join("base")),
        StateDir::new(root.join("state")),
    )
}

fn worker(config: FirecrackerConfig) -> anyhow::Result<FirecrackerProvider> {
    let launcher = Arc::new(DirectLauncher::new(config.binary.clone()));
    Ok(FirecrackerProvider::new(config, launcher)?)
}

/// Kills a checkpoint writer at each step, then starts a worker on the same directories:
/// the committed checkpoints stay readable and the half-written one is removed.
#[tokio::test]
async fn startup_clears_a_checkpoint_a_dead_writer_left_half_written() -> TestResult {
    if let Some(cut) = SystemEnv.var_os(CUT_ENV) {
        return Ok(write_until_cut(&std::env::current_dir()?, cut.to_str().context("writer cut")?).await?);
    }
    let test_name = std::thread::current().name().context("libtest case name")?.to_owned();
    for cut in [
        "staged",
        "state-written",
        "partial-memory",
        "before-commit",
        "after-commit",
    ] {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("checkpoints");
        let old = store(&dir, 2)?
            .commit_captured(LocalSnapshot::fixture(tmp.path(), 1)?)
            .await?;
        let mut writer = tokio::process::Command::new(std::env::current_exe()?);
        writer
            .args(["--exact", &test_name])
            .current_dir(&dir)
            .env(CUT_ENV, cut)
            .kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(15), writer.output()).await??;
        assert_eq!(output.status.code(), Some(WRITER_EXIT), "{cut}: {output:?}");

        let reopened = store(&dir, 2)?;
        let visible = reopened.digests().await;
        assert!(visible.contains(&old.digest), "{cut}: previous checkpoint missing");
        assert_eq!(visible.len(), if cut == "after-commit" { 2 } else { 1 }, "{cut}");
        for digest in &visible {
            let held = reopened.hold(digest).await.context("visible checkpoint must open")?;
            let files = held.files();
            let is_new = digest != &old.digest;
            let state = if is_new { b"new-state".as_slice() } else { b"state" };
            let rootfs = if is_new { b"new-rootfs".as_slice() } else { b"rootfs" };
            assert_eq!(tokio::fs::read(files.vm_state()).await?, state, "{cut}");
            assert_eq!(tokio::fs::read(files.rootfs()).await?, rootfs, "{cut}");
            let memory = tokio::fs::read(files.memory()).await?;
            assert_eq!(memory.len(), 1024 * 1024, "{cut}");
            assert!(memory.iter().all(|&byte| byte == u8::from(is_new)), "{cut}");
            let machine = RestoreMachine {
                memory: MemoryMib::new(1)?,
                vcpus: VcpuCount::new(2)?,
                rootfs_max_bytes: 1024,
            };
            assert!(files.restore_metadata(machine).await?.is_some(), "{cut}");
        }

        let mut config = worker_config(tmp.path());
        config.snapshots = Some(reopened.config.clone());
        worker(config)?.recover_stale().await?;
        assert_eq!(
            std::fs::read_dir(&dir)?.count(),
            visible.len(),
            "{cut}: startup removes the half-written checkpoint and keeps the rest"
        );
        assert_eq!(
            reopened.digests().await,
            visible,
            "{cut}: startup kept every committed checkpoint"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_second_worker_cannot_start_on_a_snapshot_directory_another_worker_owns() -> TestResult {
    let tmp = tempfile::tempdir()?;
    let snapshots = store(&tmp.path().join("checkpoints"), 2)?;
    let mut first = worker_config(&tmp.path().join("first"));
    first.snapshots = Some(snapshots.config.clone());
    let owner = worker(first)?;
    owner.recover_stale().await?;
    let mut second = worker_config(&tmp.path().join("second"));
    second.snapshots = Some(snapshots.config.clone());
    let staged = snapshots.stage().await?;
    assert!(worker(second)?.recover_stale().await.is_err());
    assert!(
        staged.files().vm_state().parent().is_some_and(Path::exists),
        "the owner's checkpoint in progress survives"
    );
    Ok(())
}
