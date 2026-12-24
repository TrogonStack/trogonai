//! The external ids Board keys GitHub repositories and threads by.

use super::constants::CONNECTOR_KEY;

pub(super) fn external_channel(integration_id: &str, repository_id: u64) -> String {
    format!("{CONNECTOR_KEY}:{integration_id}:repository:{repository_id}")
}

pub(super) fn issue_thread(integration_id: &str, repository_id: u64, number: u64) -> String {
    format!("{CONNECTOR_KEY}:{integration_id}:repository:{repository_id}:issue:{number}")
}

pub(super) fn pull_thread(integration_id: &str, repository_id: u64, number: u64) -> String {
    format!("{CONNECTOR_KEY}:{integration_id}:repository:{repository_id}:pull:{number}")
}
