//! Workflow decision layer as a WASM guest component.
//!
//! Exports the `trogon:decider` contract for [`trogon_workflow_domain::AdvanceWorkflow`]. The
//! guest only renders prompts and chooses the next workflow event from the state the host hands
//! it; dispatching agents, journal persistence, NATS, and process supervision all stay native.

use trogon_decider_guest_sdk::export_decider;
use trogon_workflow_domain::AdvanceWorkflow;

export_decider!(
    AdvanceWorkflow {
        type_url = "type.googleapis.com/trogonai.workflows.runs.v1alpha1.AdvanceWorkflow",
        proto = AdvanceWorkflow,
        module = "workflow.runs",
        version = "0.1.0",
        state_schema_version = "workflow.runs.state/v1",
    },
);

#[cfg(test)]
mod tests;
