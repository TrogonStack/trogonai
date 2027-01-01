#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! T3 Code task contracts: events, state, commands and owner queries, with
//! event and snapshot codecs for the decider runtime.

mod codec;
#[allow(clippy::all)]
#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        acyclic_modules,
        reason = "buffa-codegen emits each message's view module beside the message it views, so the generated tree is cyclic by construction and is not edited here"
    )
)]
mod r#gen;

pub use r#gen::trogonai::t3code::tasks::projections::v1alpha1 as projections_v1alpha1;
pub use r#gen::trogonai::t3code::tasks::queries::v1alpha1 as queries_v1alpha1;
pub use r#gen::trogonai::t3code::tasks::state::v1alpha1 as state_v1alpha1;
pub use r#gen::trogonai::t3code::tasks::v1alpha1;

pub use codec::{TaskEventPayloadError, TaskStateSnapshotPayloadError};
pub use queries_v1alpha1::__buffa::oneof::get_task_request::Task as GetTaskRequestTask;
pub use v1alpha1::__buffa::oneof::start_task_run::Source as StartTaskRunSource;
pub use v1alpha1::__buffa::oneof::task_event::Event as TaskEventCase;
pub use v1alpha1::__buffa::oneof::task_run_started::Source as TaskRunStartedSource;
pub use v1alpha1::__buffa::oneof::timer_status::Kind as TimerStatusKind;
pub use v1alpha1::__buffa::oneof::trigger::Kind as TriggerKind;
