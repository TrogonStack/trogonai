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
//! lifeline's label instead, and so does every tied container. Test networks carry the same label. When the test
//! process ends, a cleanup scoped to its lifeline id removes the containers and unused networks carrying that label,
//! and the lifeline itself. On an orderly exit or a termination signal it runs in the process; a detached watcher
//! runs it when the process is killed or aborts. Neither touches another lifeline's containers or an unlabelled
//! container. Should the watcher not survive either (the whole process tree was killed, or the `docker` command is
//! unavailable), the next test process on the host to start a lifeline removes every labelled container whose
//! lifeline no longer runs and every labelled network with no container left on it ([`reclaim`]).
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
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(unix)]
use std::process::{ChildStdin, Command, Stdio};
#[cfg(unix)]
use std::sync::{Condvar, Mutex, Once};

use futures::StreamExt;
use testcontainers_modules::testcontainers::bollard::{
    Docker,
    errors::Error as DockerError,
    models::{ContainerState, ContainerStateStatusEnum, ContainerSummary, Network},
    query_parameters::{ListNetworksOptionsBuilder, PruneContainersOptionsBuilder},
};
use testcontainers_modules::testcontainers::{
    ContainerAsync, ContainerRequest, GenericImage, Image, ImageExt,
    core::{IntoContainerPort, client::docker_client_instance},
    runners::AsyncRunner,
};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::sync::OnceCell;
use trogon_std::docker::{TEST_LIFELINE_LABEL, is_missing_container, list_by_state};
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
/// How long an orderly exit or a termination signal may take to clean up this lifeline's containers.
#[cfg(unix)]
const EXIT_CLEANUP_LIMIT: Duration = Duration::from_secs(5);

/// Held for the whole process and never dropped: the process exiting is what closes the connection.
static LIFELINE: OnceCell<Lifeline> = OnceCell::const_new();

/// The lifeline whose containers this process cleans up when it exits, and the input of the detached watcher that
/// does the same when the process cannot run its own cleanup.
#[cfg(unix)]
static EXIT_LIFELINE: Mutex<Option<String>> = Mutex::new(None);
#[cfg(unix)]
static WATCHDOG_STDIN: Mutex<Option<ChildStdin>> = Mutex::new(None);
/// Hands the exit cleanup from the `atexit` hook to [`run_exit_cleanup`]'s thread and its outcome back.
#[cfg(unix)]
static EXIT_CLEANUP: (Mutex<ExitCleanup>, Condvar) = (Mutex::new(ExitCleanup::Idle), Condvar::new());

#[cfg(unix)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum ExitCleanup {
    Idle,
    Requested,
    Finished,
}

/// Runs after the process exits, when it cannot clean up in-process, until it gets `done` from the process. It only
/// touches resources labelled with the exact lifeline id it was started for.
#[cfg(unix)]
const CLEANUP_WATCHDOG: &str = r#"
read -r marker
if [ "$marker" = "done" ]; then
  exit 0
fi
command -v docker >/dev/null 2>&1 || exit 0
lifeline="$1"
lifeline_label="$2"
if ids=$(docker ps -aq --filter "label=$lifeline_label" 2>/dev/null); then
  :
else
  ids=""
  for state in created running paused exited dead stopping; do
    listed=$(docker ps -aq --filter "label=$lifeline_label" --filter "status=$state" 2>/dev/null) || continue
    ids="$ids $listed"
  done
fi
if [ -n "$ids" ]; then
  for id in $ids; do
    docker kill "$id" >/dev/null 2>&1 || true
  done
  for id in $ids; do
    docker rm -f -v "$id" >/dev/null 2>&1 || true
  done
fi
if networks=$(docker network ls -q --filter "label=$lifeline_label" 2>/dev/null); then
  for network in $networks; do
    docker network rm "$network" >/dev/null 2>&1 || true
  done
fi
docker rm -f -v "$lifeline" >/dev/null 2>&1 || true
"#;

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
    let id = container.id().to_owned();
    #[cfg(unix)]
    prepare_exit_cleanup(&id);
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
        id,
        _container: container,
        _connection: connection,
    }
}

/// Registers the in-process exit cleanup and starts the detached watcher for this lifeline id. A failed start is
/// retried by the next process's reclaim; it never fails the test.
#[cfg(unix)]
fn prepare_exit_cleanup(id: &str) {
    let previous = {
        let mut current = EXIT_LIFELINE.lock().unwrap_or_else(|error| error.into_inner());
        current.replace(id.to_owned())
    };
    if previous.as_deref() == Some(id) {
        return;
    }
    install_watchdog(id);
    static REGISTERED: Once = Once::new();
    REGISTERED.call_once(|| {
        // Without the cleanup thread the watcher cleans up on exit.
        let spawned = std::thread::Builder::new()
            .name("trogon-nats-exit-cleanup".to_owned())
            .spawn(run_exit_cleanup);
        if spawned.is_err() {
            return;
        }
        unsafe extern "C" {
            fn atexit(callback: extern "C" fn()) -> i32;
        }
        // SAFETY: `cleanup_at_exit` is a plain `extern "C"` function that lives for the whole process.
        let _ = unsafe { atexit(cleanup_at_exit) };
    });
}

/// Starts the detached watcher and keeps its stdin open until the process exits, or tells it cleanup is done.
#[cfg(unix)]
fn install_watchdog(id: &str) {
    let watchdog = start_cleanup_watchdog(id);
    *WATCHDOG_STDIN.lock().unwrap_or_else(|error| error.into_inner()) = watchdog;
}

/// Starts a shell that waits on its stdin until this process exits, however it exits, and then cleans up this
/// lifeline's labelled resources with the Docker CLI. Its own process group keeps it out of a group termination.
#[cfg(unix)]
fn start_cleanup_watchdog(id: &str) -> Option<ChildStdin> {
    let label = format!("{TEST_LIFELINE_LABEL}={id}");
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(CLEANUP_WATCHDOG)
        .arg("trogonai-test-lifeline-watchdog")
        .arg(id)
        .arg(&label)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: this hook runs in the freshly forked child before `exec` and only establishes
    // a new session so the cleanup watcher survives termination of its parent process group.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = command.spawn().ok()?;
    child.stdin.take()
}

/// Cleanup on an orderly process exit. The watcher takes over when this fails. By the time `atexit` hooks run, the
/// exiting thread's thread-local data may already be destroyed (macOS does), and building a Tokio runtime there calls
/// `std::thread::current()`, which then aborts the process. So this only hands the cleanup to the thread
/// [`run_exit_cleanup`] runs on, whose thread-local data is intact, and waits for it, with a bound.
#[cfg(unix)]
extern "C" fn cleanup_at_exit() {
    let (state, finished) = &EXIT_CLEANUP;
    let mut current = state.lock().unwrap_or_else(|error| error.into_inner());
    if *current == ExitCleanup::Idle {
        *current = ExitCleanup::Requested;
        finished.notify_all();
    }
    let _ = finished
        .wait_timeout_while(current, EXIT_CLEANUP_LIMIT + Duration::from_secs(1), |current| {
            *current != ExitCleanup::Finished
        })
        .unwrap_or_else(|error| error.into_inner());
}

/// Waits for [`cleanup_at_exit`] to ask for the exit cleanup, runs it, and reports it finished.
#[cfg(unix)]
fn run_exit_cleanup() {
    let (state, requested) = &EXIT_CLEANUP;
    let current = state.lock().unwrap_or_else(|error| error.into_inner());
    drop(
        requested
            .wait_while(current, |current| *current != ExitCleanup::Requested)
            .unwrap_or_else(|error| error.into_inner()),
    );
    let id = EXIT_LIFELINE.lock().unwrap_or_else(|error| error.into_inner()).clone();
    if let Some(id) = id
        && cleanup_blocking(&id)
    {
        finish_watchdog();
    }
    *state.lock().unwrap_or_else(|error| error.into_inner()) = ExitCleanup::Finished;
    requested.notify_all();
}

/// Runs the lifeline-scoped cleanup synchronously, with a bound, for an exit or a termination signal.
#[cfg(unix)]
fn cleanup_blocking(id: &str) -> bool {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        return false;
    };
    let outcome = runtime.block_on(async {
        tokio::time::timeout(EXIT_CLEANUP_LIMIT, async {
            let docker = Docker::connect_with_defaults()?;
            cleanup_lifeline(&docker, id).await
        })
        .await
    });
    match outcome {
        Ok(Ok(true)) => true,
        Ok(Ok(false)) => {
            eprintln!("clean up containers of this test lifeline: some removals failed");
            false
        }
        Ok(Err(error)) => {
            eprintln!("clean up containers of this test lifeline: {error}");
            false
        }
        Err(_) => {
            eprintln!("clean up containers of this test lifeline: still running after {EXIT_CLEANUP_LIMIT:?}");
            false
        }
    }
}

/// Tells the watcher that the in-process cleanup already finished, so it exits without asking the engine again.
#[cfg(unix)]
fn finish_watchdog() {
    let mut watchdog = WATCHDOG_STDIN.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(mut stdin) = watchdog.take() {
        let _ = stdin.write_all(b"done\n");
        let _ = stdin.flush();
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

/// Removes the containers and unused networks labelled with exactly `id`, then the lifeline container `id` itself.
/// Another lifeline's resources and unlabelled containers are never touched. Reports whether every removal
/// succeeded, and logs each failure so one cleanup pass does not hide the rest.
#[cfg(unix)]
async fn cleanup_lifeline(docker: &Docker, id: &str) -> Result<bool, DockerError> {
    let lifeline_label = format!("{TEST_LIFELINE_LABEL}={id}");
    let filters = HashMap::from([("label".to_owned(), vec![lifeline_label.clone()])]);
    let listed = list_by_state(&filters, |options| docker.list_containers(options)).await?;
    let owned = listed
        .into_iter()
        .filter(|container| label(container.labels.as_ref(), TEST_LIFELINE_LABEL) == Some(id));
    let mut complete = true;
    for container in owned {
        if let Some(container_id) = container.id.as_deref()
            && let Err(error) = remove(docker, container_id).await
        {
            eprintln!("remove container {container_id} of this test lifeline: {error}");
            complete = false;
        }
    }
    for network in labelled_networks_exact(docker, &lifeline_label, id).await? {
        let Some(name) = network.name.as_deref().or(network.id.as_deref()) else {
            continue;
        };
        if let Err(error) = remove_if_unused(docker, name).await {
            eprintln!("remove network {name} of this test lifeline: {error}");
            complete = false;
        }
    }
    if let Err(error) = remove(docker, id).await {
        eprintln!("remove the test lifeline container {id}: {error}");
        complete = false;
    }
    Ok(complete)
}

/// Lists networks labelled with exactly `id`, filtering by the label value and checking it again in the reply.
#[cfg(unix)]
async fn labelled_networks_exact(docker: &Docker, label_filter: &str, id: &str) -> Result<Vec<Network>, DockerError> {
    let filters = HashMap::from([("label".to_owned(), vec![label_filter.to_owned()])]);
    let options = ListNetworksOptionsBuilder::default().filters(&filters).build();
    let networks = settled(|| docker.list_networks(Some(options.clone()))).await?;
    Ok(networks
        .into_iter()
        .filter(|network| label(network.labels.as_ref(), TEST_LIFELINE_LABEL) == Some(id))
        .collect())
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

/// One listing per state, so none includes a container stuck in `removing`; see [`list_by_state`].
async fn labelled_with(docker: &Docker, key: &str) -> Result<Vec<ContainerSummary>, DockerError> {
    let filters = HashMap::from([("label".to_owned(), vec![key.to_owned()])]);
    list_by_state(&filters, |options| docker.list_containers(options)).await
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
            let started = std::time::Instant::now();
            let id = EXIT_LIFELINE.lock().unwrap_or_else(|error| error.into_inner()).clone();
            if let Some(id) = id {
                let _ = cleanup_blocking(&id);
            }
            let remaining = WATCHDOG_GRACE.saturating_sub(started.elapsed());
            if !remaining.is_zero() {
                std::thread::sleep(remaining);
            }
            let _ = emulate_default_handler(signal);
        }
    });
}
