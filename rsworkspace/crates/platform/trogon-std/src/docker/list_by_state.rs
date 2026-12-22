//! Lists containers one state at a time, so a container stuck in `removing` cannot fail the whole listing.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::time::Duration;

use bollard::errors::Error;
use bollard::models::ContainerSummary;
use bollard::query_parameters::{ListContainersOptions, ListContainersOptionsBuilder};

use super::unknown_state::in_unknown_state;

/// The container states a listing covers, one request each, in this order.
///
/// `removing` is left out on purpose: Podman saves a container in that state before it removes the container's
/// storage and deletes it from its database, so a removal process killed in between leaves a container in
/// `removing` with no store entry (podman-container-tools/podman#30581). Every listing that includes such a
/// container then fails with 500
/// `getting container from store "<id>": container not known`, and a container being removed is gone for whoever
/// lists anyway. `restarting` is left out too: Podman rejects a status filter for a state it does not have (as it
/// rejects `dead`), and a container that restarts is running again by the next listing.
pub const LISTED_STATES: [&str; 5] = ["created", "running", "paused", "exited", "dead"];

/// How long one state's listing may go on asking again while the engine describes a container in a state bollard
/// does not know, as Podman 4.9 does while a container stops (`stopping`, `stopped`).
const SETTLE_LIMIT: Duration = Duration::from_secs(5);
const RETRY_PAUSE: Duration = Duration::from_millis(50);

/// Lists every container matching `filters`, running or not, by asking `list` for one state at a time.
///
/// `list` makes one listing request; it is given `all` set, `filters`, and one `status` filter per call. A state
/// the engine refuses as an invalid status filter (`dead` on Podman) is skipped, and a container that moved between
/// two states while the listing ran is listed once. Any other refusal fails the listing.
pub async fn list_by_state<List, Fut>(
    filters: &HashMap<String, Vec<String>>,
    mut list: List,
) -> Result<Vec<ContainerSummary>, Error>
where
    List: FnMut(Option<ListContainersOptions>) -> Fut,
    Fut: Future<Output = Result<Vec<ContainerSummary>, Error>>,
{
    let mut seen = HashSet::new();
    let mut containers = Vec::new();
    for state in LISTED_STATES {
        let mut state_filters = filters.clone();
        state_filters.insert("status".to_owned(), vec![state.to_owned()]);
        let options = ListContainersOptionsBuilder::default()
            .all(true)
            .filters(&state_filters)
            .build();
        let deadline = tokio::time::Instant::now() + SETTLE_LIMIT;
        let listed = loop {
            match list(Some(options.clone())).await {
                Err(error) if in_unknown_state(&error) && tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(RETRY_PAUSE).await;
                }
                reply => break reply,
            }
        };
        let listed = match listed {
            Ok(listed) => listed,
            // Podman has no `dead` state and rejects the filter; Docker keeps containers no removal could finish.
            Err(Error::DockerResponseServerError { .. }) if state == "dead" => continue,
            Err(error) => return Err(error),
        };
        for container in listed {
            if container.id.as_ref().is_none_or(|id| seen.insert(id.clone())) {
                containers.push(container);
            }
        }
    }
    Ok(containers)
}

#[cfg(test)]
mod tests;
