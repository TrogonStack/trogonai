//! Ties test containers to the life of the test process, however that process ends.
//!
//! Dropping a fixture removes its container, and the testcontainers watchdog removes registered containers on
//! SIGTERM, SIGINT, or SIGQUIT. Neither runs when the process aborts (a stack overflow), is killed with SIGKILL
//! (a runner timeout, the OOM killer), or never drops a fixture it keeps for the whole process. Under nextest,
//! which gives every test its own process, each such test used to leave its broker running.
//!
//! The lifeline is one small container per test process whose only process listens on a port the test process
//! holds a connection to. The kernel closes that connection when the test process goes, for any reason; the
//! listener then exits, and because it is the first process of the PID namespace every tied container joins, the
//! kernel kills those containers' processes with it. Docker then removes every container started to be removed
//! on exit, the lifeline included.
//!
//! Containers a process other than the test starts join the lifeline the same way: the Docker worker under test
//! takes the lifeline id in [`trogon_std::docker::TEST_LIFELINE_CONTAINER_ENV`] and puts its workloads in that PID
//! namespace (`killed_run_workloads` in `trogon-sandbox-docker-worker` kills a run and checks this).
//!
//! Some containers cannot share the lifeline's PID namespace: a restored process needs one of its own, and a warm-pool
//! container is reset by killing every process but its PID 1, which there would end the lifeline. Nor can a container
//! a test stops while an exec runs in it, such as an open terminal: without its own PID namespace the exec outlives
//! the container's first process, and Podman 4.9 does not remove a container with a running exec. They carry the
//! lifeline's label instead, and so does every tied container. Test networks carry the same label. The next test
//! process on the host to start a lifeline removes every labelled container whose lifeline no longer runs and every
//! labelled network with no container left on it ([`reclaim`]), the containers and networks Docker did not remove
//! on its own included.
//!
//! Observed: rootless Podman leaves the lifeline as an exited container after a SIGKILL (still there 15 s later)
//! although it was started to be removed on exit; Docker removes it. Podman 4.9 refuses the removal while a tied
//! container still shares the PID namespace and then reports the lifeline as `stopped` for good, a state bollard cannot
//! decode. The lifeline carries [`LISTENER_LABEL`], so the reclaim has the engine prune such lifelines
//! ([`prune_lifelines`]).
//!
//! The testcontainers 0.27 watchdog panics on a tied container, which Docker already removes, and so never ends
//! the process on SIGTERM, SIGINT or SIGQUIT. The lifeline ends it `WATCHDOG_GRACE` after the signal instead.

use std::time::Duration;

#[cfg(unix)]
use signal_hook::consts::{SIGINT, SIGQUIT, SIGTERM};
#[cfg(unix)]
use signal_hook::iterator::Signals;
#[cfg(unix)]
use signal_hook::low_level::emulate_default_handler;
use std::collections::{HashMap, HashSet};
use std::io::Write;

use futures::StreamExt;
use testcontainers_modules::testcontainers::bollard::{
    Docker,
    errors::Error as DockerError,
    models::{ContainerState, ContainerStateStatusEnum, ContainerSummary, Network},
    query_parameters::{ListContainersOptionsBuilder, ListNetworksOptionsBuilder, PruneContainersOptionsBuilder},
};
use testcontainers_modules::testcontainers::{
    ContainerAsync, ContainerRequest, GenericImage, Image, ImageExt,
    core::{IntoContainerPort, client::docker_client_instance},
    runners::AsyncRunner,
};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::sync::OnceCell;
use trogon_std::docker::{TEST_LIFELINE_LABEL, is_missing_container};
use trogon_std::env::{ReadEnv, SystemEnv};

use super::network::remove_if_unused;
use super::{
    ContainerStartError, NATS_IMAGE_TAG, START_TIMEOUT, failed_start, kill_then_remove, published_port, start_failure,
    start_retries::start_with_retries,
};

#[cfg(test)]
mod tests;

/// Marks a lifeline container itself.
pub(super) const LISTENER_LABEL: &str = "org.trogonai.test-lifeline.listener";
/// At most one reclaim per user on a host in this interval, so a run of many short test processes lists the engine
/// only now and then.
const RECLAIM_INTERVAL: Duration = Duration::from_secs(30);
/// What one reclaim may take; anything left over goes at the next.
const RECLAIM_LIMIT: Duration = Duration::from_secs(20);
const RECLAIM_REMOVALS_AT_ONCE: usize = 8;
/// How long a container may go on stopping; see [`settled`].
const SETTLE_LIMIT: Duration = Duration::from_secs(5);
/// Keeps the reclaim from a lifeline another process has created and not started yet.
pub(super) const RECLAIMED_LIFELINE_AGE: &str = "10m";
/// The start time both engines report for a container that never started.
const NEVER: &str = "0001-01-01T00:00:00Z";
pub(super) const PORT: u16 = 9999;
/// Seconds the lifeline waits for its process to connect; well past the readiness budget below.
const ACCEPT_TIMEOUT_SECS: &str = "60";
const READY: &[u8; 6] = b"ready\n";
const READY_TIMEOUT: Duration = Duration::from_secs(15);
const READ_TIMEOUT: Duration = Duration::from_secs(2);
const RETRY_PAUSE: Duration = Duration::from_millis(50);
/// How long the watchdog gets to stop the containers that are not tied before the lifeline ends the process;
/// Docker's default stop timeout.
#[cfg(unix)]
const WATCHDOG_GRACE: Duration = Duration::from_secs(10);

/// Held for the whole process and never dropped: the process exiting is what closes the connection.
static LIFELINE: OnceCell<Lifeline> = OnceCell::const_new();

struct Lifeline {
    id: String,
    _container: ContainerAsync<GenericImage>,
    _connection: std::net::TcpStream,
}

/// The id of this process's lifeline container, started on first use. Pass `--pid container:<id>` (and `--rm`)
/// to a container started outside the fixtures here so it goes with the test process too.
pub async fn process_lifeline() -> &'static str {
    &LIFELINE.get_or_init(start).await.id
}

/// The `--label` value that ties a container started outside the fixtures here to this process's lifeline for the
/// reclaim, where it cannot share the lifeline's PID namespace.
pub async fn process_lifeline_label() -> String {
    format!("{TEST_LIFELINE_LABEL}={}", process_lifeline().await)
}

/// Starts a container of any image tied to the process lifeline, so it goes with the test process however that
/// process ends, and Docker removes it once it stops. A test that starts its own container calls
/// `start_tied(|| request)` where it would call `request.start()`. Not for a container that is stopped and started
/// again: Docker would remove it at the first stop.
///
/// `build` makes the request of one attempt: a start that meets a taken host port or another Docker server error is
/// repeated like the brokers' are, and testcontainers cannot repeat a request it was given.
pub async fn start_tied<I: Image>(
    build: impl Fn() -> ContainerRequest<I>,
) -> Result<ContainerAsync<I>, ContainerStartError> {
    start_with_retries("start a tied test container", || async {
        let request = tie(build(), true).await;
        failed_start::start_or_remove(request, |request| request.start()).await
    })
    .await
}

/// Joins the request to the process lifeline. With `remove_on_exit`, Docker also removes the container once it
/// stops, which a container that is stopped and started again must not ask for.
pub(super) async fn tie<I: Image>(request: ContainerRequest<I>, remove_on_exit: bool) -> ContainerRequest<I> {
    let lifeline = process_lifeline().await;
    let previous = request.host_config_modifier().cloned();
    // A request that already chose its own startup budget keeps it.
    let request = if request.startup_timeout().is_none() {
        request.with_startup_timeout(START_TIMEOUT)
    } else {
        request
    };
    request
        .with_label(TEST_LIFELINE_LABEL, lifeline)
        .with_host_config_modifier(move |host| {
            if let Some(previous) = &previous {
                previous(host);
            }
            host.pid_mode = Some(format!("container:{lifeline}"));
            if remove_on_exit {
                host.auto_remove = Some(true);
            }
        })
}

async fn start() -> Lifeline {
    let (lifeline, ()) = tokio::join!(start_listener(), reclaim_when_due());
    lifeline
}

pub(super) fn listener_request() -> ContainerRequest<GenericImage> {
    // The pinned NATS image is already pulled for the brokers, and its busybox `nc` accepts one client, then
    // runs a shell that writes `ready` to it and reads until it goes. `-w` bounds the wait for that client, so a
    // process that dies before it connects does not leave the lifeline listening.
    GenericImage::new("nats", NATS_IMAGE_TAG)
        .with_entrypoint("nc")
        .with_exposed_port(PORT.tcp())
        .with_label(LISTENER_LABEL, "true")
        .with_cmd([
            "-w",
            ACCEPT_TIMEOUT_SECS,
            "-l",
            "-p",
            &PORT.to_string(),
            "-e",
            "sh",
            "-c",
            "echo ready; exec cat >/dev/null",
        ])
        .with_startup_timeout(START_TIMEOUT)
        .with_host_config_modifier(|host| host.auto_remove = Some(true))
}

/// Retried like the brokers: the daemon of a loaded host answers some creates and starts with a server error.
pub(super) async fn start_listener_container(
    build: impl Fn() -> ContainerRequest<GenericImage>,
) -> ContainerAsync<GenericImage> {
    const WHAT: &str = "start the test process lifeline container";
    start_with_retries(WHAT, || {
        failed_start::start_or_remove(build(), |request| request.start())
    })
    .await
    .unwrap_or_else(|error| panic!("{}", start_failure(WHAT, error.attempts, &error.source)))
}

async fn start_listener() -> Lifeline {
    let container = start_listener_container(listener_request).await;
    let host = container.get_host().await.expect("get lifeline container host");
    let port = published_port(&container, PORT).await;
    let connection = tokio::time::timeout(READY_TIMEOUT, async {
        loop {
            if let Some(connection) = connect(&format!("{host}:{port}")).await {
                break connection;
            }
            tokio::time::sleep(RETRY_PAUSE).await;
        }
    })
    .await
    .expect("the lifeline container accepts the test process");
    #[cfg(unix)]
    end_on_termination_signal();
    Lifeline {
        id: container.id().to_owned(),
        _container: container,
        _connection: connection,
    }
}

/// Runs [`reclaim`] unless another process on the host is running one or ran one within [`RECLAIM_INTERVAL`]. A
/// failure only delays the reclaim to the next process, so it is reported and never fails the test.
async fn reclaim_when_due() {
    let Some(claim) = claim_reclaim() else {
        return;
    };
    match tokio::time::timeout(RECLAIM_LIMIT, reclaim()).await {
        Ok(Ok(())) => {
            let _ = claim.set_modified(std::time::SystemTime::now());
        }
        Ok(Err(error)) => eprintln!("reclaim containers of ended test processes: {error}"),
        Err(_) => eprintln!("reclaim containers of ended test processes: still running after {RECLAIM_LIMIT:?}"),
    }
}

/// The locked marker of the last finished reclaim, when one is due. The lock goes with the process, however it ends.
fn claim_reclaim() -> Option<std::fs::File> {
    // One marker per user: another user's marker in a shared temp directory is not writable.
    let user = SystemEnv.var("USER").unwrap_or_default();
    let path = std::env::temp_dir().join(format!("trogonai-test-lifeline-reclaim-{user}"));
    let marker = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .ok()?;
    marker.try_lock().ok()?;
    let metadata = marker.metadata().ok()?;
    // A new marker is empty: no reclaim has finished yet. A finished one writes a byte.
    let due = metadata.len() == 0
        || metadata
            .modified()
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_none_or(|elapsed| elapsed >= RECLAIM_INTERVAL);
    if !due {
        return None;
    }
    (&marker).write_all(b"r").ok()?;
    Some(marker)
}

/// Removes every container labelled with a lifeline that no longer runs, and the lifelines that ended. A lifeline
/// runs as long as its test process, and nothing is labelled with it before it runs, so this never touches a live
/// process's containers, whatever version of this code started them.
pub(super) async fn reclaim() -> Result<(), Box<dyn std::error::Error>> {
    Ok(reclaim_from(&docker_client_instance().await?).await?)
}

async fn reclaim_from(docker: &Docker) -> Result<(), DockerError> {
    let labelled = labelled_with(docker, TEST_LIFELINE_LABEL).await?;
    let labelled_networks = labelled_networks_with(docker, TEST_LIFELINE_LABEL).await?;
    let owners = labelled
        .iter()
        .filter_map(|container| label(container.labels.as_ref(), TEST_LIFELINE_LABEL))
        .chain(
            labelled_networks
                .iter()
                .filter_map(|network| label(network.labels.as_ref(), TEST_LIFELINE_LABEL)),
        )
        .map(str::to_owned)
        .collect::<HashSet<_>>();
    let mut ended = HashSet::new();
    for owner in owners {
        if lifeline_ended(docker, &owner).await? {
            ended.insert(owner);
        }
    }
    let owned = labelled.iter().filter(|container| {
        label(container.labels.as_ref(), TEST_LIFELINE_LABEL).is_some_and(|owner| ended.contains(owner))
    });
    remove_all(docker, owned).await;
    remove_networks(docker, &labelled_networks, &ended).await;
    // After the containers tied to them: Podman refuses to remove a container whose PID namespace another one shares.
    match prune_lifelines(docker, LISTENER_LABEL, Some(RECLAIMED_LIFELINE_AGE)).await {
        // Every test process starts with a reclaim, so waiting for the other prune would hold up a test. Whatever
        // that prune leaves goes at a later reclaim.
        Err(error) if prune_running(&error) => Ok(()),
        pruned => pruned,
    }
}

/// Has the engine remove the containers with `label` that do not run and are older than `age`. Not a listing and
/// removals from here: one lifeline in a state bollard cannot decode fails the whole listing. Fails with
/// [`prune_running`] while the engine runs another prune, whoever asked for that one.
pub(super) async fn prune_lifelines(docker: &Docker, label: &str, age: Option<&str>) -> Result<(), DockerError> {
    let mut filters = HashMap::from([("label".to_owned(), vec![label.to_owned()])]);
    if let Some(age) = age {
        filters.insert("until".to_owned(), vec![age.to_owned()]);
    }
    let options = PruneContainersOptionsBuilder::default().filters(&filters).build();
    settled(|| docker.prune_containers(Some(options.clone()))).await?;
    Ok(())
}

/// Docker runs one prune at a time and answers 409 to any other. How long that lasts depends on what the running prune
/// removes.
pub(super) fn prune_running(error: &DockerError) -> bool {
    matches!(error, DockerError::DockerResponseServerError { status_code: 409, message }
        if message.contains("a prune operation is already running"))
}

async fn remove_networks(docker: &Docker, networks: &[Network], ended: &HashSet<String>) {
    for network in networks {
        if !label(network.labels.as_ref(), TEST_LIFELINE_LABEL).is_some_and(|owner| ended.contains(owner)) {
            continue;
        }
        let Some(name) = network.name.as_deref().or(network.id.as_deref()) else {
            continue;
        };
        if let Err(error) = remove_if_unused(docker, name).await {
            eprintln!("remove network {name} of an ended test process: {error}");
        }
    }
}

async fn remove_all(docker: &Docker, containers: impl Iterator<Item = &ContainerSummary>) {
    futures::stream::iter(containers.filter_map(|container| container.id.as_deref()))
        .for_each_concurrent(RECLAIM_REMOVALS_AT_ONCE, |id| async move {
            if let Err(error) = remove(docker, id).await {
                eprintln!("remove container {id} of an ended test process: {error}");
            }
        })
        .await;
}

/// One listing per state, so none includes a container stuck in `removing`: rootless Podman can keep one with no
/// store entry after a failed removal, and then fails every listing that includes it. Podman has no `dead` state and
/// rejects it.
async fn labelled_with(docker: &Docker, key: &str) -> Result<Vec<ContainerSummary>, DockerError> {
    let mut containers = Vec::new();
    for state in ["created", "running", "paused", "exited", "dead"] {
        let filters = HashMap::from([
            ("label".to_owned(), vec![key.to_owned()]),
            ("status".to_owned(), vec![state.to_owned()]),
        ]);
        let options = ListContainersOptionsBuilder::default()
            .all(true)
            .filters(&filters)
            .build();
        match settled(|| docker.list_containers(Some(options.clone()))).await {
            Ok(listed) => containers.extend(listed),
            Err(DockerError::DockerResponseServerError { .. }) if state == "dead" => {}
            Err(error) => return Err(error),
        }
    }
    Ok(containers)
}

async fn labelled_networks_with(docker: &Docker, key: &str) -> Result<Vec<Network>, DockerError> {
    let filters = HashMap::from([("label".to_owned(), vec![key.to_owned()])]);
    let options = ListNetworksOptionsBuilder::default().filters(&filters).build();
    settled(|| docker.list_networks(Some(options.clone()))).await
}

fn label<'a>(labels: Option<&'a HashMap<String, String>>, key: &str) -> Option<&'a str> {
    labels?.get(key).map(String::as_str)
}

async fn lifeline_ended(docker: &Docker, id: &str) -> Result<bool, DockerError> {
    match docker.inspect_container(id, None).await {
        Ok(inspected) => Ok(inspected.state.as_ref().is_some_and(ended)),
        Err(error) if gone(&error, id) || stopped(&error) => Ok(true),
        Err(error) => Err(error),
    }
}

/// A container that is `created` has ended if it ever started: a reboot makes Podman 4.9 report every container it had
/// not seen exit as `created` again, with its start time kept. One that is about to start has no start time.
fn ended(state: &ContainerState) -> bool {
    match state.status {
        Some(
            ContainerStateStatusEnum::EXITED | ContainerStateStatusEnum::DEAD | ContainerStateStatusEnum::REMOVING,
        ) => true,
        Some(ContainerStateStatusEnum::CREATED) => state
            .started_at
            .as_deref()
            .is_some_and(|started| !started.is_empty() && started != NEVER),
        _ => false,
    }
}

/// Podman 4.9 reports a container that stops as `stopping`, then `stopped` until its cleanup has run. Docker has no
/// such states, so bollard rejects the whole reply.
pub(super) fn stopped(error: &DockerError) -> bool {
    matches!(error, DockerError::JsonDataError { message, .. }
        if message.contains("variant `stopping`") || message.contains("variant `stopped`"))
}

/// Asks again while a container in the reply is still stopping ([`stopped`]).
pub(super) async fn settled<T, F>(ask: impl Fn() -> F) -> Result<T, DockerError>
where
    F: Future<Output = Result<T, DockerError>>,
{
    let deadline = tokio::time::Instant::now() + SETTLE_LIMIT;
    loop {
        match ask().await {
            Err(error) if stopped(&error) && tokio::time::Instant::now() < deadline => {
                tokio::time::sleep(RETRY_PAUSE).await;
            }
            reply => return reply,
        }
    }
}

async fn remove(docker: &Docker, id: &str) -> Result<(), DockerError> {
    match kill_then_remove(docker, id).await {
        // 409: already being removed.
        Err(DockerError::DockerResponseServerError { status_code: 409, .. }) => Ok(()),
        Err(error) if gone(&error, id) => Ok(()),
        removed => removed,
    }
}

/// Also counts a container Podman keeps in `removing` with no store entry ("container not known"), which the reclaim
/// can do nothing about.
pub(super) fn gone(error: &DockerError, id: &str) -> bool {
    is_missing_container(error, id)
        || matches!(error, DockerError::DockerResponseServerError { status_code: 500, message }
            if message.contains("container not known"))
}

/// Docker can accept a connection on the published port before `nc` listens and then close it, so only a
/// connection that reads `ready` reached the listener.
async fn connect(address: &str) -> Option<std::net::TcpStream> {
    let mut stream = TcpStream::connect(address).await.ok()?;
    let mut ready = [0; READY.len()];
    tokio::time::timeout(READ_TIMEOUT, stream.read_exact(&mut ready))
        .await
        .ok()?
        .ok()?;
    if &ready != READY {
        return None;
    }
    // Out of the runtime that made it: a `#[tokio::test]` runtime ends with its test, and the connection
    // has to outlive every one of them.
    stream.into_std().ok()
}

/// Ends the process the way a termination signal would have, once the watchdog had its time; see the module docs.
/// Goes with testcontainers 0.29, whose watchdog ends the process itself (#3094).
#[cfg(unix)]
fn end_on_termination_signal() {
    let Ok(mut signals) = Signals::new([SIGINT, SIGTERM, SIGQUIT]).inspect_err(|error| {
        eprintln!("a termination signal may not end this test process: {error}");
    }) else {
        return;
    };
    std::thread::spawn(move || {
        for signal in signals.forever() {
            std::thread::sleep(WATCHDOG_GRACE);
            let _ = emulate_default_handler(signal);
        }
    });
}
