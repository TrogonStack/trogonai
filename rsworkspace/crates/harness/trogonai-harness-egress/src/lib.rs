#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! Host-owned HTTPS proxy for an isolated command's only egress route.
//! The guest receives a public CA certificate and secret placeholders only.
//! Upstream TLS trusts the bundled public roots, plus any extra roots the host
//! selected for the process; those never reach the guest.

#![forbid(unsafe_code)]

mod constants;
mod http;
mod policy;
#[cfg(test)]
mod tests;
mod tls;
mod upstream;

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use constants::IO_TIMEOUT;
pub use constants::{MAX_BODY_BYTES, MAX_CONNECTIONS, MAX_RESPONSE_BYTES};
use policy::Target;
pub use policy::{EgressConfig, PolicyMode};
use tls::CertificateAuthority;
use trogonai_harness_host_native::tls_roots::ExtraTlsRoots;
use upstream::Upstream;

/// An egress rejection or bounded transport failure. Messages never include
/// request contents, secret values, or upstream error details.
#[derive(Debug, thiserror::Error)]
pub enum EgressError {
    /// The host policy is invalid.
    #[error("invalid egress policy: {0}")]
    Configuration(&'static str),
    /// The destination, method, path, or resolved address is prohibited.
    #[error("egress request denied")]
    Denied,
    /// A placeholder is unknown or outside its exact binding scope.
    #[error("egress secret scope denied")]
    SecretScope,
    /// HTTP input is unsupported or ambiguous.
    #[error("invalid egress HTTP request")]
    Protocol,
    /// A request or response exceeded a configured bound.
    #[error("egress size limit exceeded")]
    Limit,
    /// Certificate generation or TLS negotiation failed.
    #[error("egress TLS failed")]
    Tls,
    /// The checked upstream transport failed.
    #[error("egress upstream failed")]
    Upstream,
    /// Local socket or stream I/O failed.
    #[error("egress I/O failed")]
    Io(#[from] std::io::Error),
}

struct Engine {
    config: EgressConfig,
    ca: CertificateAuthority,
    upstream: Upstream,
    warnings: AtomicU64,
    connection_token: [u8; 32],
}

impl Engine {
    fn execute(&self, mut request: http::Request, authority: Option<&Target>) -> Result<http::Response, EgressError> {
        let raw = if let Some(authority) = authority {
            if !request.target.starts_with('/') || request.target.starts_with("//") {
                return Err(EgressError::Denied);
            }
            format!(
                "{}{}",
                authority.url.retrieval_url().trim_end_matches('/'),
                request.target
            )
        } else {
            request.target.clone()
        };
        let target = Target::parse(&raw)?;
        if let Some(authority) = authority
            && target.origin != authority.origin
        {
            return Err(EgressError::Denied);
        }
        let host = request.headers.get("host").ok_or(EgressError::Protocol)?;
        let host_target = Target::parse(&format!("https://{host}/"))?;
        if target.origin != host_target.origin || host_target.url.path_query() != "/" {
            return Err(EgressError::Denied);
        }
        let warning = self.config.authorize(&target, &request.method)?;
        for value in request.headers.values_mut() {
            let substituted = self.config.substitute(&target, &request.method, value.as_bytes())?;
            *value = String::from_utf8(substituted).map_err(|_| EgressError::SecretScope)?;
        }
        request.body = self.config.substitute(&target, &request.method, &request.body)?;
        if warning {
            self.warnings.fetch_add(1, Ordering::Relaxed);
        }
        let mut response = self.upstream.send(&target, request)?;
        response.body = self.config.redact_response(response.body)?;
        for value in response.headers.values_mut() {
            *value = String::from_utf8(self.config.redact_response(value.as_bytes().to_vec())?)
                .map_err(|_| EgressError::Protocol)?;
        }
        if response.body.len() > MAX_RESPONSE_BYTES {
            return Err(EgressError::Limit);
        }
        Ok(response)
    }

    fn serve(&self, mut stream: impl Read + Write) -> Result<(), EgressError> {
        let mut token = [0; 32];
        stream.read_exact(&mut token)?;
        if token != self.connection_token {
            return Err(EgressError::Denied);
        }
        let request = match http::read_request(&mut stream) {
            Ok(request) => request,
            Err(error) => {
                let _ = http::write_error(&mut stream, &error);
                return Err(error);
            }
        };
        if request.method == "CONNECT" {
            let target = match Target::parse(&format!("https://{}/", request.target)) {
                Ok(target) if request.body.is_empty() && target.url.path_query() == "/" => target,
                _ => {
                    let error = EgressError::Denied;
                    let _ = http::write_error(&mut stream, &error);
                    return Err(error);
                }
            };
            let config = self.ca.server_config(target.url.canonical_host())?;
            stream.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")?;
            stream.flush()?;
            let connection = rustls::ServerConnection::new(config).map_err(|_| EgressError::Tls)?;
            let mut tls = rustls::StreamOwned::new(connection, stream);
            let result = http::read_request(&mut tls).and_then(|request| self.execute(request, Some(&target)));
            let result = match result {
                Ok(response) => http::write_response(&mut tls, response),
                Err(error) => {
                    let _ = http::write_error(&mut tls, &error);
                    Err(error)
                }
            };
            tls.conn.send_close_notify();
            let _ = tls.flush();
            result
        } else {
            match self.execute(request, None) {
                Ok(response) => http::write_response(&mut stream, response),
                Err(error) => {
                    let _ = http::write_error(&mut stream, &error);
                    Err(error)
                }
            }
        }
    }
}

/// A loopback listener and private certificate authority owned by one isolated
/// execution host. Dropping it closes admitted sockets and joins its workers.
pub struct EgressProxy {
    address: SocketAddr,
    engine: Arc<Engine>,
    stop: Arc<AtomicBool>,
    connections: Arc<Mutex<BTreeMap<u64, TcpStream>>>,
    listener: Option<JoinHandle<()>>,
}

impl EgressProxy {
    /// Starts an ephemeral loopback listener with a fresh host-only CA key.
    ///
    /// `extra_roots` are trusted for upstream TLS in addition to the bundled
    /// public roots, never in their place. They do not change the CA the guest
    /// trusts, which is always this proxy's own.
    pub fn start(config: EgressConfig, extra_roots: Option<&ExtraTlsRoots>) -> Result<Self, EgressError> {
        Self::start_with_upstream(config, Upstream::new(extra_roots))
    }

    fn start_with_upstream(config: EgressConfig, upstream: Upstream) -> Result<Self, EgressError> {
        let socket = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
        socket.set_nonblocking(true)?;
        let address = socket.local_addr()?;
        let mut connection_token = [0; 32];
        rustls::crypto::aws_lc_rs::default_provider()
            .secure_random
            .fill(&mut connection_token)
            .map_err(|_| EgressError::Tls)?;
        let engine = Arc::new(Engine {
            config,
            upstream,
            ca: CertificateAuthority::new()?,
            warnings: AtomicU64::new(0),
            connection_token,
        });
        let stop = Arc::new(AtomicBool::new(false));
        let connections = Arc::new(Mutex::new(BTreeMap::new()));
        let worker_engine = engine.clone();
        let worker_stop = stop.clone();
        let worker_connections = connections.clone();
        let listener = std::thread::Builder::new()
            .name("trogonai-egress".into())
            .spawn(move || {
                accept_connections(socket, worker_engine, worker_stop, worker_connections);
            })?;
        Ok(Self {
            address,
            engine,
            stop,
            connections,
            listener: Some(listener),
        })
    }

    /// Address consumed by the host-side isolated transport relay.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.address
    }

    /// Public trust certificate installed in the guest. It contains no private key.
    #[must_use]
    pub fn ca_pem(&self) -> &str {
        self.engine.ca.pem()
    }

    /// Host-only relay preface required before the guest's HTTP bytes. Never
    /// include this token in guest files, environment variables, or diagnostics.
    #[must_use]
    pub fn connection_token(&self) -> &[u8; 32] {
        &self.engine.connection_token
    }

    /// Requests permitted only because the policy selected warning mode.
    #[must_use]
    pub fn warning_count(&self) -> u64 {
        self.engine.warnings.load(Ordering::Relaxed)
    }
}

fn accept_connections(
    listener: TcpListener,
    engine: Arc<Engine>,
    stop: Arc<AtomicBool>,
    connections: Arc<Mutex<BTreeMap<u64, TcpStream>>>,
) {
    let mut next = 0;
    let mut workers = Vec::<JoinHandle<()>>::new();
    while !stop.load(Ordering::Relaxed) {
        workers.retain(|worker| !worker.is_finished());
        match listener.accept() {
            Ok((stream, _)) => {
                let mut active = connections.lock().unwrap_or_else(|error| error.into_inner());
                if active.len() >= MAX_CONNECTIONS {
                    let _ = stream.shutdown(Shutdown::Both);
                    continue;
                }
                if stream.set_nonblocking(false).is_err()
                    || stream.set_read_timeout(Some(IO_TIMEOUT)).is_err()
                    || stream.set_write_timeout(Some(IO_TIMEOUT)).is_err()
                {
                    continue;
                }
                let Ok(control) = stream.try_clone() else {
                    continue;
                };
                next += 1;
                let index = next;
                active.insert(index, control);
                drop(active);
                let engine = engine.clone();
                let active = connections.clone();
                match std::thread::Builder::new()
                    .name("trogonai-egress-connection".into())
                    .spawn(move || {
                        let _ = engine.serve(stream);
                        active.lock().unwrap_or_else(|error| error.into_inner()).remove(&index);
                    }) {
                    Ok(worker) => workers.push(worker),
                    Err(_) => {
                        connections
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .remove(&index);
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(10))
            }
            Err(_) => break,
        }
    }
    for stream in connections.lock().unwrap_or_else(|error| error.into_inner()).values() {
        let _ = stream.shutdown(Shutdown::Both);
    }
    for worker in workers {
        let _ = worker.join();
    }
}

impl Drop for EgressProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for stream in self
            .connections
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .values()
        {
            let _ = stream.shutdown(Shutdown::Both);
        }
        if let Some(listener) = self.listener.take() {
            let _ = listener.join();
        }
    }
}
