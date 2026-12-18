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
//! takes the lifeline id in `SANDBOX_DOCKER_TEST_LIFELINE_CONTAINER` and puts its workloads in that PID namespace
//! (`killed_run_workloads` in `trogon-sandbox-docker-worker` kills a run and checks this).
//!
//! Observed: rootless Podman leaves the lifeline as an exited container after a SIGKILL (still there 15 s later)
//! although it was started to be removed on exit; Docker removes it. It holds nothing, so a `podman container
//! prune` clears it.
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
use testcontainers_modules::testcontainers::{
    ContainerAsync, ContainerRequest, GenericImage, Image, ImageExt, TestcontainersError, core::IntoContainerPort,
    runners::AsyncRunner,
};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::sync::OnceCell;

use super::{
    NATS_IMAGE_TAG, START_ATTEMPTS, START_RETRY_PAUSE, failed_start, is_transient_docker_failure, published_port,
};

/// Names the lifeline a container is tied to.
const LABEL: &str = "org.trogonai.test-lifeline";
const PORT: u16 = 9999;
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

/// Starts a container of any image tied to the process lifeline, so it goes with the test process however that
/// process ends, and Docker removes it once it stops. A test that starts its own container calls `.start_tied()`
/// where it would call `.start()`. Not for a container that is stopped and started again: Docker would remove it at
/// the first stop.
pub trait StartTied<I: Image>: Into<ContainerRequest<I>> + Send {
    fn start_tied(self) -> impl Future<Output = Result<ContainerAsync<I>, TestcontainersError>> + Send {
        async move { tie(self.into(), true).await.start().await }
    }
}

impl<I: Image, R: Into<ContainerRequest<I>> + Send> StartTied<I> for R {}

/// Joins the request to the process lifeline. With `remove_on_exit`, Docker also removes the container once it
/// stops, which a container that is stopped and started again must not ask for.
pub(super) async fn tie<I: Image>(request: ContainerRequest<I>, remove_on_exit: bool) -> ContainerRequest<I> {
    let lifeline = process_lifeline().await;
    let previous = request.host_config_modifier().cloned();
    request
        .with_label(LABEL, lifeline)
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
    // The pinned NATS image is already pulled for the brokers, and its busybox `nc` accepts one client, then
    // runs a shell that writes `ready` to it and reads until it goes. `-w` bounds the wait for that client, so a
    // process that dies before it connects does not leave the lifeline listening.
    let build = || {
        GenericImage::new("nats", NATS_IMAGE_TAG)
            .with_entrypoint("nc")
            .with_exposed_port(PORT.tcp())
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
            .with_host_config_modifier(|host| {
                host.auto_remove = Some(true);
                for mapping in host
                    .port_bindings
                    .as_mut()
                    .into_iter()
                    .flat_map(|bindings| bindings.values_mut().flatten().flatten())
                {
                    mapping.host_ip = Some("127.0.0.1".to_owned());
                }
            })
    };
    // Retried like the brokers: a loaded CI daemon answers some creates and starts with a server error.
    let mut attempt = 1;
    let container = loop {
        match failed_start::start_or_remove(build(), |request| request.start()).await {
            Ok(container) => break container,
            Err(error) if attempt < START_ATTEMPTS && is_transient_docker_failure(&error) => {
                tokio::time::sleep(START_RETRY_PAUSE * attempt).await;
                attempt += 1;
            }
            Err(error) => panic!("start the test process lifeline container: {error}"),
        }
    };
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
