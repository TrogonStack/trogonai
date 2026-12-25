use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

use anyhow::{Context, Result, ensure};
use prost::Message;

use super::{checksum, digest};
use crate::{
    valid_token,
    wire::{TargetHistory, TargetReceipt},
};

fn genesis(target: &str) -> String {
    digest(&[b"verification.local-target.v1", target.as_bytes()])
}

static TEMP: AtomicU64 = AtomicU64::new(0);

fn plain_file(path: &Path) -> Result<()> {
    ensure!(
        path.symlink_metadata()?.is_file(),
        "local target expected a regular file"
    );
    Ok(())
}

fn sync_directory(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}

fn replace(dir: &Path, name: &str, bytes: &[u8]) -> Result<()> {
    let scratch = dir.join(format!(
        ".stage-{}-{}",
        std::process::id(),
        TEMP.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = File::create_new(&scratch)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(scratch, dir.join(name))?;
    sync_directory(dir)
}

pub(super) struct Store {
    pub(super) id: String,
    path: PathBuf,
}

impl Store {
    pub(super) fn open(root: &Path, id: &str) -> Result<Self> {
        ensure!(valid_token(id), "invalid local target");
        let root = root
            .canonicalize()
            .context("create a private operator directory before opening a local target")?;
        let path = root.join(id);
        match fs::create_dir(&path) {
            Ok(()) => {
                File::create_new(path.join("lock"))?.sync_all()?;
                let initial = TargetHistory {
                    target_id: id.to_owned(),
                    head_digest: genesis(id),
                    ..Default::default()
                };
                replace(&path, "history.pb", &initial.encode_to_vec())?;
                sync_directory(&root)?;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                ensure!(path.symlink_metadata()?.is_dir(), "refusing an indirect local target");
            }
            Err(err) => return Err(err.into()),
        }
        let store = Self {
            id: id.to_owned(),
            path,
        };
        store.read_locked(|_| Ok(()))?;
        Ok(store)
    }

    pub(super) fn read_locked<T>(&self, run: impl FnOnce(&TargetHistory) -> Result<T>) -> Result<T> {
        ensure!(self.path.symlink_metadata()?.is_dir(), "missing local target");
        let lock_path = self.path.join("lock");
        plain_file(&lock_path)?;
        let lock = File::options().read(true).write(true).open(lock_path)?;
        lock.lock()?;
        let file = self.path.join("history.pb");
        plain_file(&file)?;
        let bytes = fs::read(file)?;
        let history = TargetHistory::decode(bytes.as_slice())?;
        ensure!(
            history.encode_to_vec() == bytes,
            "unsupported or malformed target journal"
        );
        ensure!(history.target_id == self.id, "different target history");
        let mut digest = genesis(&self.id);
        let mut seen = BTreeSet::new();
        for record in &history.receipts {
            ensure!(
                record.target_id == self.id && record.previous_digest == digest && seen.insert(&record.operation),
                "inconsistent target history"
            );
            digest = checksum(&record.encode_to_vec());
        }
        ensure!(digest == history.head_digest, "target history digest mismatch");
        run(&history)
    }

    pub(super) fn commit(
        &self,
        operation: &str,
        intent: &str,
        run: impl FnOnce(&TargetHistory) -> Result<TargetReceipt>,
    ) -> Result<TargetReceipt> {
        ensure!(valid_token(operation), "invalid target operation");
        self.read_locked(|history| {
            if let Some(existing) = history.receipts.iter().find(|r| r.operation == operation) {
                ensure!(
                    existing.request_digest == intent,
                    "target operation reused with different intent"
                );
                return Ok(existing.clone());
            }
            let mut receipt = run(history)?;
            receipt.target_id.clone_from(&self.id);
            receipt.operation = operation.to_owned();
            receipt.request_digest = intent.to_owned();
            receipt.previous_digest.clone_from(&history.head_digest);
            receipt.evidence_ref.clear();
            receipt.evidence_ref = checksum(&receipt.encode_to_vec());
            let mut next = history.clone();
            next.head_digest = checksum(&receipt.encode_to_vec());
            next.receipts.push(receipt.clone());
            replace(&self.path, "history.pb", &next.encode_to_vec())?;
            Ok(receipt)
        })
    }

    pub(super) fn stage(&self, bytes: &[u8], expected: &str) -> Result<Vec<u8>> {
        ensure!(checksum(bytes) == expected, "component digest mismatch");
        let file = format!("{expected}.wasm");
        if !self.path.join(&file).try_exists()? {
            replace(&self.path, &file, bytes)?;
        }
        self.read_component(expected)
    }

    pub(super) fn read_component(&self, expected: &str) -> Result<Vec<u8>> {
        ensure!(
            expected.len() == 64 && expected.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid artifact digest"
        );
        let file = self.path.join(format!("{expected}.wasm"));
        plain_file(&file)?;
        ensure!(file.metadata()?.len() <= 64 * 1024 * 1024, "oversized component");
        let bytes = fs::read(file)?;
        ensure!(
            checksum(&bytes) == expected,
            "retained component differs from its verified digest"
        );
        Ok(bytes)
    }
}
