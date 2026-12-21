//! What the host does on the way down.

use trogonai_harness_host::trace_log;
use trogonai_harness_types::time::UnixMillis;

use crate::subagent_execution::owner::{Owner, ResumeAccess};
use crate::subagent_execution::tool_host_runtime::runtime::{Runtime, trace_id};

use crate::subagent_execution::tool_host_runtime::constants::TRACE_SCOPE;

impl Runtime<'_> {
    /// Closes `owner` and, if it ever ran anything, reconciles the tree one
    /// last time.
    ///
    /// A host going away leaves every child it started mid-flight looking
    /// exactly like a child whose host crashed. This pass is what tells the two
    /// apart while the difference is still known.
    ///
    /// A pass that refuses is traced and swallowed. The host is going away
    /// either way, and there is no one left to answer.
    ///
    /// All of that is what Rust does on drop, so what is left is the part that is behavior, and
    /// the name says so.
    ///
    /// There is no thread to join under the cooperative ruling, and a pass that was handed back
    /// as a future is either already driven or already dropped, so the join has no counterpart.
    ///
    /// One owner rather than two is also what keeps the answer honest: a fresh owner would
    /// report `started_any` false and skip the pass every time.
    pub async fn host_exit(&self, owner: &mut Owner<'_>, access: &ResumeAccess<'_>, timestamp_ms: UnixMillis) {
        let had_owned_work = owner.started_any();
        owner.shutdown();
        if !had_owned_work {
            return;
        }
        match owner
            .recover_tree(access, self.host, self.root_id(), timestamp_ms)
            .await
        {
            // The pass may have finished one-off children that ran here, so
            // their worktrees are settled now rather than by the next host.
            Ok(report) if report.work_completed > 0 => self.settle_recovered_worktrees().await,
            Ok(_) => {}
            Err(error) => {
                trace_log!(
                    self.host.tracer,
                    TRACE_SCOPE,
                    "host exit recovery failed root_id={} outcome={}",
                    trace_id(self.root_id().as_str()),
                    error
                );
            }
        }
    }
}

#[cfg(test)]
mod tests;
