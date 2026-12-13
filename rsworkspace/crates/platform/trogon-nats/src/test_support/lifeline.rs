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

use std::time::Duration;

use testcontainers_modules::testcontainers::{
    ContainerAsync, ContainerRequest, GenericImage, Image, ImageExt, core::IntoContainerPort, runners::AsyncRunner,
};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::sync::OnceCell;

use super::{NATS_IMAGE_TAG, failed_start};

/// Names the lifeline a container is tied to.
const LABEL: &str = "org.trogonai.test-lifeline";
const PORT: u16 = 9999;
const READY: &[u8; 6] = b"ready\n";
const READY_TIMEOUT: Duration = Duration::from_secs(15);
const READ_TIMEOUT: Duration = Duration::from_secs(2);
const RETRY_PAUSE: Duration = Duration::from_millis(50);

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

/// Joins the request to the process lifeline. With `remove_on_exit`, Docker also removes the container once it
/// stops, which a container that is stopped and started again must not ask for.
pub(super) async fn tie_to_process<I: Image>(
    request: ContainerRequest<I>,
    remove_on_exit: bool,
) -> ContainerRequest<I> {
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
    // The pinned NATS image is already pulled for the brokers and its busybox has `sh` and `nc`. `nc` writes
    // `ready` to the one client it accepts and then reads until that client goes.
    let request = GenericImage::new("nats", NATS_IMAGE_TAG)
        .with_entrypoint("sh")
        .with_exposed_port(PORT.tcp())
        .with_cmd(["-c", &format!("echo ready | nc -l -p {PORT}")])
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
        });
    let container = failed_start::start_or_remove(request, |request| request.start())
        .await
        .expect("start the test process lifeline container");
    let host = container.get_host().await.expect("get lifeline container host");
    let port = container
        .get_host_port_ipv4(PORT)
        .await
        .expect("get lifeline container port");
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
