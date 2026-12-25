//! Lists containers one state at a time, so a container stuck in `removing` cannot fail the whole listing.

use std::collections::{HashMap, HashSet};
use std::future::Future;

use bollard::errors::Error;
use bollard::models::ContainerSummary;
use bollard::query_parameters::{ListContainersOptions, ListContainersOptionsBuilder};

use super::constants::{ENGINE_SPECIFIC_STATES, LIST_TIMEOUT, LISTED_STATES, RETRY_PAUSE, SETTLE_LIMIT};
use super::unknown_state::in_unknown_state;

/// Whether an engine response refuses the `state` status filter because the engine has no such state.
pub fn is_absent_state_refusal(state: &str, error: &Error) -> bool {
    matches!(error, Error::DockerResponseServerError { message, .. } if is_absent_state_refusal_message(state, message))
}

/// Whether an engine diagnostic refuses the `state` status filter because the engine has no such state.
///
/// Only the states in [`ENGINE_SPECIFIC_STATES`] qualify. A refusal of any other state says nothing about its
/// containers.
pub fn is_absent_state_refusal_message(state: &str, message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    ENGINE_SPECIFIC_STATES.contains(&state)
        && message.contains(state)
        && ["unknown container state", "invalid argument", "invalid filter"]
            .iter()
            .any(|refusal| message.contains(refusal))
}

/// Lists every container matching `filters`, running or not, by asking `list` for one state at a time.
///
/// `list` makes one listing request; it is given `all` set, `filters`, and one `status` filter per call. A state
/// the engine does not have and refuses as a filter (`dead` on Podman, `stopping` on Docker) is skipped, and a
/// container that moved between two states while the listing ran is listed once. Any other refusal fails the listing.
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
        let settle_deadline = tokio::time::Instant::now() + SETTLE_LIMIT;
        let listed = loop {
            match tokio::time::timeout(LIST_TIMEOUT, list(Some(options.clone()))).await {
                Err(_) => {
                    break Err(Error::IOError {
                        err: std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            format!("listing containers in state {state} exceeded {LIST_TIMEOUT:?}"),
                        ),
                    });
                }
                Ok(reply) => match reply {
                    Err(error) if in_unknown_state(&error) && tokio::time::Instant::now() < settle_deadline => {
                        tokio::time::sleep(RETRY_PAUSE).await;
                    }
                    reply => break reply,
                },
            }
        };
        let listed = match listed {
            Ok(listed) => listed,
            // The engine has no such state, so no container can be in it and the listing is still complete.
            Err(error) if is_absent_state_refusal(state, &error) => continue,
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
