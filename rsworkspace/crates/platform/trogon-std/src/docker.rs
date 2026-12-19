//! What the Docker sandbox crates and the container test fixtures share: how an engine says a container is gone, and
//! the names that tie a container to a test process.

mod constants;
mod missing_container;

pub use constants::{TEST_LIFELINE_CONTAINER_ENV, TEST_LIFELINE_LABEL};
pub use missing_container::is_missing_container;
