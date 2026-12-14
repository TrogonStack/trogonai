use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::process;

use anyhow::{ensure, Context, Result};
use serde::Serialize;
use serde_json::json;

use super::{Pause, Reservation};

fn append(dir: &Path, file: &str, record: &impl Serialize) -> Result<()> {
    fs::create_dir_all(dir)?;
    let mut entry = serde_json::to_vec(record)?;
    entry.push(b'\n');
    let mut ledger = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(file))?;
    ledger.write_all(&entry)?;
    ledger.sync_all()?;
    Ok(())
}

// This provider deliberately honors every call, even when the key repeats.
pub(super) async fn reserve(
    dir: &Path,
    order_id: &str,
    worker_id: &str,
    key: &str,
    pause: Pause,
) -> Result<Reservation> {
    append(
        dir,
        "attempts.jsonl",
        &json!({"orderId": order_id, "providerKey": key}),
    )?;
    pause.at(Pause::AfterDispatch, dir).await?;
    let reservation = Reservation {
        order_id: order_id.to_owned(),
        reservation_id: format!("{order_id}-reservation"),
        worker_id: worker_id.to_owned(),
        pid: process::id(),
        provider_key: key.to_owned(),
    };
    append(dir, "reservations.jsonl", &reservation)?;
    pause.at(Pause::AfterCommit, dir).await?;
    Ok(reservation)
}

pub(super) fn lookup(dir: &Path, order_id: &str, key: &str) -> Result<Reservation> {
    append(
        dir,
        "lookups.jsonl",
        &json!({"orderId": order_id, "providerKey": key}),
    )?;
    let ledger = fs::read_to_string(dir.join("reservations.jsonl"))
        .context("reservation ledger unavailable")?;
    let mut receipt = None;
    for line in ledger.split_inclusive('\n') {
        ensure!(line.ends_with('\n'), "incomplete reservation record");
        let entry: Reservation =
            serde_json::from_str(line).context("invalid reservation record")?;
        ensure!(
            !entry.provider_key.is_empty()
                && !entry.worker_id.is_empty()
                && entry.pid != 0
                && !entry.order_id.is_empty()
                && entry.reservation_id == format!("{}-reservation", entry.order_id),
            "inconsistent reservation record"
        );
        if entry.provider_key == key {
            ensure!(
                entry.order_id == order_id,
                "provider key belongs to another order"
            );
            ensure!(receipt.is_none(), "ambiguous provider key");
            receipt = Some(entry);
        }
    }
    receipt.context("no confirmed reservation for this provider key")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    struct LedgerDir(PathBuf);

    impl LedgerDir {
        fn new() -> Result<Self> {
            let dir = std::env::temp_dir()
                .join(format!("recovery-ledger-{:032x}", rand::random::<u128>()));
            fs::create_dir(&dir)?;
            Ok(Self(dir))
        }
    }

    impl Drop for LedgerDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn a_second_call_leaves_a_second_ledger_entry() -> Result<()> {
        let dir = LedgerDir::new()?;
        let first = reserve(&dir.0, "order-test", "worker-a", "key", Pause::None).await?;
        let second = reserve(&dir.0, "order-test", "worker-b", "key", Pause::None).await?;
        let ledger = fs::read_to_string(dir.0.join("reservations.jsonl"))?;
        let records = ledger
            .lines()
            .map(serde_json::from_str::<Reservation>)
            .collect::<serde_json::Result<Vec<_>>>()?;
        assert_eq!(records, vec![first, second]);
        assert_eq!(
            fs::read_to_string(dir.0.join("attempts.jsonl"))?
                .lines()
                .count(),
            2
        );
        assert!(lookup(&dir.0, "order-test", "key")
            .unwrap_err()
            .to_string()
            .contains("ambiguous"));
        Ok(())
    }

    #[tokio::test]
    async fn lookup_requires_the_exact_order_and_key_and_never_reserves() -> Result<()> {
        let dir = LedgerDir::new()?;
        assert!(lookup(&dir.0, "order", "key").is_err());
        assert!(!dir.0.join("reservations.jsonl").exists());
        let original = reserve(&dir.0, "order", "worker-a", "key", Pause::None).await?;
        reserve(&dir.0, "order", "worker-b", "other-key", Pause::None).await?;
        let committed = fs::read(dir.0.join("reservations.jsonl"))?;
        let attempts = fs::read(dir.0.join("attempts.jsonl"))?;
        assert_eq!(lookup(&dir.0, "order", "key")?, original);
        assert!(lookup(&dir.0, "order", "missing").is_err());
        assert!(lookup(&dir.0, "other-order", "key").is_err());
        assert_eq!(fs::read(dir.0.join("reservations.jsonl"))?, committed);
        assert_eq!(fs::read(dir.0.join("attempts.jsonl"))?, attempts);
        assert_eq!(
            fs::read_to_string(dir.0.join("lookups.jsonl"))?
                .lines()
                .count(),
            4
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_match_cannot_hide_a_corrupt_or_partial_record() -> Result<()> {
        let dir = LedgerDir::new()?;
        reserve(&dir.0, "order", "worker-a", "key", Pause::None).await?;
        let path = dir.0.join("reservations.jsonl");
        let complete = fs::read_to_string(&path)?;
        for corrupted in [
            format!("{complete}invalid\n"),
            complete.trim_end().to_string(),
            complete.replace("order-reservation", "other-reservation"),
        ] {
            fs::write(&path, corrupted)?;
            assert!(lookup(&dir.0, "order", "key").is_err());
        }
        Ok(())
    }

    #[tokio::test]
    async fn failed_commit_leaves_an_attempt_only() -> Result<()> {
        let dir = LedgerDir::new()?;
        fs::create_dir(dir.0.join("reservations.jsonl"))?;
        assert!(reserve(&dir.0, "order", "worker-a", "key", Pause::None)
            .await
            .is_err());
        let attempt: serde_json::Value =
            serde_json::from_slice(&fs::read(dir.0.join("attempts.jsonl"))?)?;
        assert_eq!(attempt, json!({"orderId": "order", "providerKey": "key"}));
        assert!(lookup(&dir.0, "order", "key").is_err());
        Ok(())
    }
}
