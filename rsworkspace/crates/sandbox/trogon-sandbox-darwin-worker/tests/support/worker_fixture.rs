use std::path::Path;
use trogon_sandbox_contract::WorkerId;

pub struct WorkerFixture<'a> {
    pub worker: &'a WorkerId,
    pub terminal_trust_file: &'a Path,
}
