//! Query entry points for the alternative projection backends (e.g. Postgres),
//! reading from the Postgres table. The default NATS read-model
//! queries remain at the crate root ([`crate::get_schedule`],
//! [`crate::list_schedules`]).

pub use crate::queries::projection::{get_schedule, get_schedule_for_owner, list_schedules, list_schedules_for_owner};
