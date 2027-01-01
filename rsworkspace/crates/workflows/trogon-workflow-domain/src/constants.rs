/// Module name reported to the decider host.
pub const WORKFLOW_MODULE: &str = "workflow.runs";
/// Module version reported to the decider host.
pub const WORKFLOW_MODULE_VERSION: &str = "0.1.0";
/// State schema version the WIT session snapshot frame carries.
pub const WORKFLOW_STATE_SCHEMA_VERSION: &str = "workflow.runs.state/v1";

/// Persistent type URL of the workflow decision command.
pub const ADVANCE_WORKFLOW_TYPE_URL: &str = "type.googleapis.com/trogonai.workflows.runs.v1alpha1.AdvanceWorkflow";
/// Persistent type URL of the node-entered event.
pub const NODE_ENTERED_TYPE_URL: &str = "type.googleapis.com/trogonai.workflows.runs.v1alpha1.NodeEntered";
/// Persistent type URL of the node-output-recorded event.
pub const NODE_OUTPUT_TYPE_URL: &str = "type.googleapis.com/trogonai.workflows.runs.v1alpha1.NodeOutputRecorded";
/// Persistent type URL of the repeat-iteration event.
pub const REPEAT_ITERATION_TYPE_URL: &str = "type.googleapis.com/trogonai.workflows.runs.v1alpha1.RepeatIteration";

/// Byte budget for a rendered template or a recorded output, matching the native runner.
pub const MAX_BYTES: usize = 1024 * 1024;
/// Static step budget for one run, matching the native runner.
pub const MAX_STEPS: usize = 50;
