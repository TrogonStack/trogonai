//! T3 Code task contracts: events, state, commands and owner queries, with
//! event and snapshot codecs for the decider runtime.

mod codec;

pub use crate::r#gen::trogonai::t3code::tasks::projections::v1alpha1 as projections_v1alpha1;
pub use crate::r#gen::trogonai::t3code::tasks::queries::v1alpha1 as queries_v1alpha1;
pub use crate::r#gen::trogonai::t3code::tasks::state::v1alpha1 as state_v1alpha1;
pub use crate::r#gen::trogonai::t3code::tasks::v1alpha1;

pub use codec::{TaskEventPayloadError, TaskStateSnapshotPayloadError};
pub use v1alpha1::__buffa::oneof::start_task_run::Source as StartTaskRunSource;
pub use v1alpha1::__buffa::oneof::task_event::Event as TaskEventCase;
pub use v1alpha1::__buffa::oneof::task_run_started::Source as TaskRunStartedSource;
pub use v1alpha1::__buffa::oneof::timer_status::Kind as TimerStatusKind;
pub use v1alpha1::__buffa::oneof::trigger::Kind as TriggerKind;
