//! Pipeline DAG and independent review-panel decisions for one Team job.
//!
//! One stream holds the admitted plan, activations, accepted results and
//! recorded reviews. The trusted host supplies Agent identity; this module
//! never looks up membership. Snapshots never authorize progress.

mod cancel_job;
mod codec;
mod constants;
mod domain;
mod error;
mod events;
mod open_job;
mod plan;
mod state;
mod submit_result;
mod submit_review;

pub use cancel_job::CancelJob;
pub use constants::WORKFLOW_HISTORY_LIMIT;
pub use domain::{
    AgentId, Dependency, EvidenceRef, JobId, JobPlan, JobScope, PanelDef, PanelId, RequestId, ResultId, ReviewId,
    StepDef, StepId, WorkflowStreamId,
};
pub use error::WorkflowError;
pub use events::{
    JobCancelled, JobOpened, PanelActivated, PanelSatisfied, ReviewRecorded, StepActivated, StepResultAccepted,
    WorkflowEvent,
};
pub use open_job::OpenJob;
pub use state::{PanelStatus, StepStatus, WorkflowPhase, WorkflowSnapshot, WorkflowState};
pub use submit_result::SubmitStepResult;
pub use submit_review::SubmitReview;
