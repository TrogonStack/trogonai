//! Lists containers one state at a time, so a container stuck in `removing` cannot fail the whole listing.

use std::collections::{HashMap, HashSet};
use std::future::Future;

use bollard::errors::Error;
use bollard::models::ContainerSummary;
use bollard::query_parameters::{ListContainersOptions, ListContainersOptionsBuilder};

use super::constants::{LISTED_STATES, RETRY_PAUSE, SETTLE_LIMIT};
use super::unknown_state::in_unknown_state;

/// Whether an engine response is the known Podman refusal of the `dead` status filter.
pub fn is_dead_state_filter_refusal(error: &Error) -> bool {
    matches!(error, Error::DockerResponseServerError { message, .. } if is_dead_state_filter_refusal_message(message))
}

/// Whether an engine diagnostic is the known Podman refusal of the `dead` status filter.
pub fn is_dead_state_filter_refusal_message(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    message.contains("dead") && (message.contains("unknown container state") || message.contains("invalid argument"))
}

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
            match tokio::time::timeout_at(deadline, list(Some(options.clone()))).await {
                Err(_) => {
                    break Err(Error::IOError {
                        err: std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            format!("listing containers in state {state} exceeded {SETTLE_LIMIT:?}"),
                        ),
                    });
                }
                Ok(reply) => match reply {
                    Err(error) if in_unknown_state(&error) && tokio::time::Instant::now() < deadline => {
                        tokio::time::sleep(RETRY_PAUSE).await;
                    }
                    reply => break reply,
                },
            }
        };
        let listed = match listed {
            Ok(listed) => listed,
            // Podman has no `dead` state and rejects the filter; Docker keeps containers no removal could finish.
            Err(error) if state == "dead" && is_dead_state_filter_refusal(&error) => continue,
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
