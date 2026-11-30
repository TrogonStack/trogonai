use rusqlite::{OptionalExtension as _, params};

use super::*;
use crate::terminal_receipt::{TerminalQuery, TerminalReason};

impl AttemptLedger {
    /// Records the owner only from a verified launch. An unknown cleanup can create a tombstone but cannot create this row.
    pub async fn register_terminal_owner(&self, query: &TerminalQuery) -> Result<(), AttemptLedgerError> {
        self.check_backing_file()?;
        let db = self.database.lock().await;
        let state = self
            .read(&db, &query.identity.target.attempt_id)?
            .ok_or(AttemptLedgerError::ReceiptWithoutAttempt)?;
        if state.identity != query.identity
            || state.tenant.as_ref() != Some(&query.tenant)
            || !state.allocation_started
            || state.backend_cleaned
        {
            return Err(AttemptLedgerError::ReceiptMismatch);
        }
        let changed = db.execute(
            "INSERT INTO terminal_owners(attempt_id,tenant) VALUES(?1,?2) ON CONFLICT(attempt_id) DO UPDATE SET tenant=excluded.tenant WHERE tenant=excluded.tenant",
            params![query.identity.target.attempt_id.as_str(),query.tenant.as_str()],
        )?;
        if changed != 1 {
            return Err(AttemptLedgerError::ReceiptMismatch);
        }
        Ok(())
    }

    pub async fn record_cpu_stop(
        &self,
        query: &TerminalQuery,
        reason: TerminalReason,
    ) -> Result<(), AttemptLedgerError> {
        self.check_backing_file()?;
        let db = self.database.lock().await;
        let state = self
            .read(&db, &query.identity.target.attempt_id)?
            .ok_or(AttemptLedgerError::ReceiptWithoutAttempt)?;
        if state.identity != query.identity || state.tenant.as_ref() != Some(&query.tenant) {
            return Err(AttemptLedgerError::ReceiptMismatch);
        }
        let changed = db.execute(
            "UPDATE terminal_owners SET reason=COALESCE(reason,?3) WHERE attempt_id=?1 AND tenant=?2",
            params![
                query.identity.target.attempt_id.as_str(),
                query.tenant.as_str(),
                serde_json::to_string(&reason)?
            ],
        )?;
        if changed != 1 {
            return Err(AttemptLedgerError::ReceiptMismatch);
        }
        Ok(())
    }

    /// Reads a completed local teardown. This lookup never mutates a missing or unfinished attempt.
    pub async fn terminal_reason(&self, query: &TerminalQuery) -> Result<Option<TerminalReason>, AttemptLedgerError> {
        self.check_backing_file()?;
        let db = self.database.lock().await;
        let Some(state) = self.read(&db, &query.identity.target.attempt_id)? else {
            return Ok(None);
        };
        if state.identity != query.identity
            || state.tenant.as_ref() != Some(&query.tenant)
            || state.phase != AttemptPhase::Cleaned
            || !state.backend_cleaned
        {
            return Ok(None);
        }
        let row: Option<Option<String>> = db
            .query_row(
                "SELECT reason FROM terminal_owners WHERE attempt_id=?1 AND tenant=?2",
                params![query.identity.target.attempt_id.as_str(), query.tenant.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        match row {
            None => Ok(None),
            Some(None) => Ok(Some(TerminalReason::WorkerStopped)),
            Some(Some(reason)) => Ok(Some(serde_json::from_str(&reason)?)),
        }
    }
}
