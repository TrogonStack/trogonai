//! What the Docker sandbox crates and the container test fixtures share: how an engine says a container is
//! gone, being removed or in a state bollard does not know, and the names that tie a container to a test process.

mod constants;
mod list_by_state;
mod missing_container;
mod removal_in_progress;
mod unknown_state;

pub use constants::{LISTED_STATES, TEST_LIFELINE_CONTAINER_ENV, TEST_LIFELINE_LABEL, TEST_LIFELINE_LABEL_ONLY_ENV};
pub use list_by_state::{is_absent_state_refusal, is_absent_state_refusal_message, list_by_state, list_by_state_until};
pub use missing_container::is_missing_container;
pub use removal_in_progress::is_removal_in_progress;
pub use unknown_state::in_unknown_state;
