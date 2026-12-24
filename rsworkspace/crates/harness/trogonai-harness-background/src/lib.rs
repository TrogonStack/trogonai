#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! Processes the runtime started and left running, and what it says when it wants a
//! person's attention.
//!
//! Notifications cover the moment a turn finishes or waits on an answer.
//! Reconstruction budgets cap how much rule discovery a bounded resume may do.
//! Managed-record checks say whether legacy background files beside a session
//! are still readable.

#![forbid(unsafe_code)]

mod constants;
pub mod managed_record_check;
pub mod notification;
pub mod notification_queue;
pub mod project_instruction_files;
pub mod reconstruction_budget;
pub mod sound;

pub use managed_record_check::{BackgroundManagedRecordCheck, ManagedRecordCheck, inspect_background_managed_children};
pub use project_instruction_files::loads_project_instruction_files;
pub use reconstruction_budget::{Admission, CANDIDATE_LIMIT, READ_LIMIT, ReconstructionBudget};
