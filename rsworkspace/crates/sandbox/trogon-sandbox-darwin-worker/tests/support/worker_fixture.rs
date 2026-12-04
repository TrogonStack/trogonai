#[path = "lifecycle_fixture.rs"]
mod lifecycle_fixture;
pub use lifecycle_fixture::Lifecycle;
use std::path::Path;
use trogon_sandbox_contract::WorkerId;

pub struct WorkerFixture<'a> {
    pub worker: &'a WorkerId,
    pub terminal_trust_file: &'a Path,
    pub lifecycle: Option<Lifecycle<'a>>,
    pub probe: Option<&'a Path>,
    pub managed_slots: Option<&'a Path>,
}
