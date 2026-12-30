//! Holding an ACP session's prompts to a task contract a client supplied.
//!
//! A client names a contract on `session/new`, `session/load` or
//! `session/resume` through `_meta.trogonai.contract`, in the same document
//! `ask --contract` reads. The first prompt of the session decides what the
//! session is held to, exactly as `ask` does
//! ([`trogonai_harness_agent::contract_gate::contract_start`]): a recorded
//! contract is restored with its baseline and spent claims, a new id replaces
//! it, and one that would loosen it is refused. The contract is recorded in the
//! session log before the turn and again after it.

use std::path::Path;
use std::sync::Arc;

use serde_json::Value;
use trogonai_harness_agent::contract_gate::{ActiveContract, ContractStart, contract_start};
use trogonai_harness_session::event_log::Event;
use trogonai_harness_session::task_contract::TaskContractRecord;
use trogonai_harness_types::UnixMillis;
use trogonai_harness_types::contract::TaskContract;

use crate::active_session::ActiveSessionState;
use crate::server::ServerHost;

mod constants;
pub use constants::CONTRACT_FIELD;

/// Reads the contract a session request named, if it named one.
///
/// # Errors
///
/// Returns the reason a named contract is not a contract.
pub fn contract_from_params(params: Option<&Value>) -> Result<Option<TaskContract>, String> {
    let Some(value) = crate::wire::trogonai::meta_field(params, CONTRACT_FIELD) else {
        return Ok(None);
    };
    TaskContract::from_json(&value.to_string())
        .map(Some)
        .map_err(|error| format!("_meta.trogonai.contract: {error}"))
}

impl ActiveSessionState {
    /// Records the contract this session is held to, as it stands now.
    ///
    /// # Errors
    ///
    /// Returns why the session log refused the snapshot.
    pub(crate) async fn persist_task_contract(
        &self,
        host: &ServerHost,
        record: TaskContractRecord,
    ) -> Result<(), String> {
        let mut log = self.log.lock().await;
        let Some(writable) = log.as_mut() else {
            if self.wasm.borrow().is_some() {
                return self
                    .history_turn_committer
                    .commit_task_contract(self, host, record)
                    .await
                    .map_err(|error| error.to_string());
            }
            // A transient session holds its contract for this connection only.
            return Ok(());
        };
        let cancel = trogonai_harness_host::CancelToken::new();
        let mut session_host = host.session_host();
        session_host.cancel = &cancel;
        let now =
            UnixMillis::from_system_time(host.clock.now()).ok_or_else(|| "the clock is before 1970".to_owned())?;
        writable
            .append_event(Event::TaskContractRecorded(Box::new(record)), now, &session_host)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    /// Decides what the session's prompts are held to, and records it.
    ///
    /// A decision that succeeds is final for the session until the client
    /// names another contract. One that fails is made again on every prompt,
    /// so a refused contract fails each prompt rather than leaving the next
    /// one held to nothing.
    ///
    /// # Errors
    ///
    /// Returns a message naming why the session cannot be held to the contract
    /// its client named: one that would loosen the recorded contract, no
    /// checker on this host, or protected files that could not be measured.
    pub(crate) async fn start_task_contract(&self, host: &ServerHost, workspace_root: &Path) -> Result<(), String> {
        if self.contract_started.get() {
            return Ok(());
        }
        // The request stays pending until it is decided successfully: a
        // refused contract must fail every prompt until the client names
        // another, never let a later prompt run held to nothing.
        let given = self.contract_request.borrow().clone();
        let held = self.decide_task_contract(host, workspace_root, given).await?;
        if let Some(active) = &held {
            self.persist_task_contract(host, active.record()).await?;
        }
        self.contract_request.borrow_mut().take();
        self.contract_started.set(true);
        let Some(active) = held else {
            return Ok(());
        };
        self.contract.hold(Arc::new(active));
        Ok(())
    }

    /// The contract the session's prompts are held to from now on, if any.
    async fn decide_task_contract(
        &self,
        host: &ServerHost,
        workspace_root: &Path,
        given: Option<TaskContract>,
    ) -> Result<Option<ActiveContract>, String> {
        let stored = self
            .log
            .lock()
            .await
            .as_ref()
            .and_then(|writable| writable.state().task_contract.current().cloned())
            .or_else(|| self.wasm.borrow().as_ref()?.state.task_contract.current().cloned());
        let start = contract_start(stored, given).map_err(|conflict| format!("ContractConflict: {conflict}"))?;
        if start == ContractStart::Unheld {
            return Ok(None);
        }
        let checker = host
            .contract_checker
            .as_ref()
            .and_then(|open| open(workspace_root.to_path_buf()))
            .ok_or_else(|| "ContractCheckerUnavailable: this host cannot judge task contracts".to_owned())?;
        let active = match start {
            ContractStart::Unheld => return Ok(None),
            ContractStart::Activate(contract) => ActiveContract::activate(contract, checker)
                .await
                .map_err(|error| format!("ContractBaselineFailed: {error}"))?,
            ContractStart::Restore { record, tightened } => {
                let restored = ActiveContract::restore(&record, checker);
                if let Some(tighter) = tightened {
                    restored
                        .tighten(tighter)
                        .await
                        .map_err(|error| format!("ContractBaselineFailed: {error}"))?;
                }
                restored
            }
        };
        Ok(Some(active))
    }
}

#[cfg(test)]
mod tests;
