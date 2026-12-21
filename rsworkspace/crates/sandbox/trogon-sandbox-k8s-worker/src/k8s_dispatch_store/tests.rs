use std::time::Duration;

use rusqlite::{Connection, TransactionBehavior};
use trogon_sandbox_contract::{LeaseId, WorkerId};

use super::K8sDispatchStore;

/// The store shares its file with the attempt ledger's own connection. A write that meets the ledger mid-commit
/// waits for it rather than failing the dispatch with `SQLITE_BUSY`.
#[test]
fn a_store_write_waits_for_another_connection_to_commit() -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("attempts.sqlite3");
    let store = K8sDispatchStore::open(&path, WorkerId::new("worker-a")?, "fixture")?;

    let mut other = Connection::open(&path)?;
    let (locked, wait) = std::sync::mpsc::channel();
    let holder = std::thread::spawn(move || -> rusqlite::Result<()> {
        let tx = other.transaction_with_behavior(TransactionBehavior::Exclusive)?;
        let _ = locked.send(());
        std::thread::sleep(Duration::from_millis(300));
        tx.commit()
    });
    wait.recv()?;
    store.forget(&LeaseId::new("lease-a"))?;
    holder.join().map_err(|_| "lock holder panicked")??;
    Ok(())
}
