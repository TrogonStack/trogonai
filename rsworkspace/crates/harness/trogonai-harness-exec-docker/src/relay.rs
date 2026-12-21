use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use trogonai_harness_host::ProcessError;

use crate::control;
use crate::relay_protocol::{self as protocol, Frame, MAX_CONNECTIONS, MAX_FRAME};

mod constants;

pub(crate) use constants::GUEST_PROGRAM;

/// Host-owned proxy kept alive for every command using its relay.
///
/// The endpoint must be a loopback listener. Only the public CA is delivered
/// to the guest; policy and secret material remain in this object on the host.
pub trait EgressBroker: Send + Sync {
    /// Loopback endpoint that accepts HTTP proxy connections.
    fn local_addr(&self) -> SocketAddr;
    /// Public certificate trusted by clients inside the container.
    fn ca_pem(&self) -> &str;
    /// Host-only listener authentication, never delivered to the guest.
    fn connection_token(&self) -> &[u8; 32];
}

type Connections = Arc<Mutex<HashMap<u32, TcpStream>>>;

pub(crate) struct Relay {
    child: Child,
    stopped: Arc<AtomicBool>,
    connections: Connections,
    worker: Option<thread::JoinHandle<()>>,
}

impl Relay {
    pub(crate) fn start(
        docker: &Path,
        name: &str,
        proxy: &dyn EgressBroker,
        cancellation: &control::Cancellation,
    ) -> Result<Self, ProcessError> {
        cancellation.check()?;
        if !proxy.local_addr().ip().is_loopback() {
            return Err(ProcessError::SpawnFailed(
                "egress broker must listen on loopback".into(),
            ));
        }
        if proxy.ca_pem().len() > 65_536 || !proxy.ca_pem().starts_with("-----BEGIN CERTIFICATE-----") {
            return Err(ProcessError::SpawnFailed("invalid public egress CA".into()));
        }
        let install = [
            "exec".into(),
            "--interactive".into(),
            name.into(),
            GUEST_PROGRAM.into(),
            "--install-ca".into(),
        ];
        let started = Instant::now();
        loop {
            let reply = control::control_with_input(
                docker,
                &install,
                Some(proxy.ca_pem().as_bytes().to_vec()),
                Some(cancellation),
            )?;
            cancellation.check()?;
            if reply.status.success() {
                break;
            }
            if started.elapsed() >= Duration::from_secs(5) {
                return Err(ProcessError::SpawnFailed(
                    "egress relay CA installation failed; image must contain trogonai-egress-relay".into(),
                ));
            }
            thread::sleep(Duration::from_millis(25));
        }
        cancellation.check()?;
        let mut child = control::docker_command(docker)
            .args(["exec", "--interactive", name, GUEST_PROGRAM, "--serve"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| ProcessError::SpawnFailed(e.to_string()))?;
        let output = Arc::new(Mutex::new(child.stdin.take().expect("relay stdin")));
        let input = child.stdout.take().expect("relay stdout");
        let stopped = Arc::new(AtomicBool::new(false));
        let connections: Connections = Arc::new(Mutex::new(HashMap::new()));
        let worker_stopped = Arc::clone(&stopped);
        let worker_connections = Arc::clone(&connections);
        let address = proxy.local_addr();
        let token = *proxy.connection_token();
        let (ready, readiness) = mpsc::sync_channel(1);
        let worker = thread::spawn(move || {
            let _ = pump(
                input,
                output,
                &worker_connections,
                &worker_stopped,
                address,
                token,
                ready,
            );
            worker_stopped.store(true, Ordering::Release);
            if let Ok(connections) = worker_connections.lock() {
                for stream in connections.values() {
                    let _ = stream.shutdown(Shutdown::Both);
                }
            }
        });
        let relay = Self {
            child,
            stopped,
            connections,
            worker: Some(worker),
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            cancellation.check()?;
            let remaining = deadline.saturating_duration_since(Instant::now());
            match readiness.recv_timeout(remaining.min(Duration::from_millis(25))) {
                Ok(()) => {
                    cancellation.check()?;
                    return Ok(relay);
                }
                Err(mpsc::RecvTimeoutError::Timeout) if !remaining.is_zero() => {}
                Err(_) => {
                    return Err(ProcessError::SpawnFailed(
                        "egress relay did not report readiness; command will not run without enforced egress".into(),
                    ));
                }
            }
        }
    }

    pub(crate) fn failed(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Ok(connections) = self.connections.lock() {
            for stream in connections.values() {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn pump(
    mut input: impl Read,
    output: Arc<Mutex<impl Write + Send + 'static>>,
    connections: &Connections,
    stopped: &Arc<AtomicBool>,
    proxy: SocketAddr,
    token: [u8; 32],
    ready: mpsc::SyncSender<()>,
) -> io::Result<()> {
    if protocol::read(&mut input)? != Frame::Ready {
        return Err(io::Error::other("relay sent no readiness frame"));
    }
    ready.send(()).map_err(|_| io::Error::other("relay owner stopped"))?;
    let mut workers = Workers {
        handles: Vec::new(),
        stopped: Arc::clone(stopped),
        connections: Arc::clone(connections),
    };
    while !stopped.load(Ordering::Acquire) {
        match protocol::read(&mut input)? {
            Frame::Open(id) => {
                workers.handles.retain(|worker| !worker.is_finished());
                if connections.lock().map_err(poisoned)?.contains_key(&id) {
                    return Err(io::Error::other("duplicate relay connection ID"));
                }
                if connections.lock().map_err(poisoned)?.len() >= MAX_CONNECTIONS
                    || workers.handles.len() >= MAX_CONNECTIONS
                {
                    protocol::write(&mut *output.lock().map_err(poisoned)?, &Frame::Close(id))?;
                    continue;
                }
                let mut stream = match TcpStream::connect_timeout(&proxy, Duration::from_secs(2)) {
                    Ok(stream) => stream,
                    Err(_) => {
                        protocol::write(&mut *output.lock().map_err(poisoned)?, &Frame::Close(id))?;
                        continue;
                    }
                };
                stream.set_read_timeout(Some(Duration::from_millis(250)))?;
                stream.set_write_timeout(Some(Duration::from_secs(2)))?;
                stream.write_all(&token)?;
                connections.lock().map_err(poisoned)?.insert(id, stream.try_clone()?);
                let output = Arc::clone(&output);
                let connections = Arc::clone(connections);
                let stopped = Arc::clone(stopped);
                workers.handles.push(thread::spawn(move || {
                    let mut buffer = [0; MAX_FRAME];
                    while !stopped.load(Ordering::Acquire) {
                        match stream.read(&mut buffer) {
                            Ok(0) => break,
                            Ok(count) => {
                                if output.lock().ok().is_none_or(|mut output| {
                                    protocol::write(&mut *output, &Frame::Data(id, buffer[..count].to_vec())).is_err()
                                }) {
                                    break;
                                }
                            }
                            Err(error)
                                if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                            Err(_) => break,
                        }
                    }
                    if let Ok(mut connections) = connections.lock() {
                        connections.remove(&id);
                    }
                    if let Ok(mut output) = output.lock() {
                        let _ = protocol::write(&mut *output, &Frame::Close(id));
                    }
                }));
            }
            Frame::Data(id, data) => {
                let stream = connections
                    .lock()
                    .map_err(poisoned)?
                    .get(&id)
                    .map(TcpStream::try_clone)
                    .transpose()?;
                if let Some(mut stream) = stream
                    && stream.write_all(&data).is_err()
                {
                    let _ = stream.shutdown(Shutdown::Both);
                }
            }
            Frame::Close(id) => {
                if let Some(stream) = connections.lock().map_err(poisoned)?.remove(&id) {
                    let _ = stream.shutdown(Shutdown::Both);
                }
            }
            Frame::Ready => return Err(io::Error::other("duplicate relay readiness frame")),
        }
    }
    Ok(())
}

fn poisoned<T>(_: std::sync::PoisonError<T>) -> io::Error {
    io::Error::other("relay lock poisoned")
}

struct Workers {
    handles: Vec<thread::JoinHandle<()>>,
    stopped: Arc<AtomicBool>,
    connections: Connections,
}
impl Drop for Workers {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        if let Ok(connections) = self.connections.lock() {
            for stream in connections.values() {
                let _ = stream.shutdown(Shutdown::Both);
            }
        }
        for worker in self.handles.drain(..) {
            let _ = worker.join();
        }
    }
}
