//! What the Docker sandbox crates and the container test fixtures share: how an engine says a container is gone or
//! in a state bollard does not know, and the names that tie a container to a test process.

mod constants;
mod missing_container;
mod unknown_state;

pub use constants::{TEST_LIFELINE_CONTAINER_ENV, TEST_LIFELINE_LABEL, TEST_LIFELINE_LABEL_ONLY_ENV};
pub use missing_container::is_missing_container;
pub use unknown_state::in_unknown_state;
