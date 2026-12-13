//! A local socket held open for one browser redirect.
//!
//! The native listener binds through `std::net`. Hosts that cannot bind a local socket report
//! [`LoopbackError::Unsupported`] through the capability boundary.

use std::io::{ErrorKind, Read as _, Write as _};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::Mutex;
use std::thread::sleep;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use trogonai_harness_host::{CancelToken, Loopback, LoopbackError, LoopbackOpener};

mod constants;
use constants::{EXCHANGE_TIMEOUT, MAX_REQUEST_BYTES, POLL, SILENCE};

/// Binds loopback sockets with the operating system's TCP stack.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeLoopback;

#[async_trait]
impl LoopbackOpener for NativeLoopback {
    async fn open(&self, path: &str, acknowledgement: &str) -> Result<Box<dyn Loopback>, LoopbackError> {
        self.open_at(None, path, acknowledgement).await
    }

    async fn open_at(
        &self,
        port: Option<u16>,
        path: &str,
        acknowledgement: &str,
    ) -> Result<Box<dyn Loopback>, LoopbackError> {
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port.unwrap_or(0))))
            .map_err(|error| not_bound(port, &error))?;
        listener
            .set_nonblocking(true)
            .map_err(|error| LoopbackError::NotOpened(error.to_string()))?;
        let bound = listener
            .local_addr()
            .map_err(|error| LoopbackError::NotOpened(error.to_string()))?
            .port();
        let ipv6_listener = port.is_some().then(|| bind_ipv6_loopback(bound)).transpose()?.flatten();
        Ok(Box::new(BoundSocket {
            listener,
            ipv6_listener,
            port: bound,
            prefix: format!("{path}?"),
            acknowledgement: acknowledgement.to_owned(),
            state: Mutex::new(None),
        }))
    }
}

fn bind_ipv6_loopback(port: u16) -> Result<Option<TcpListener>, LoopbackError> {
    match TcpListener::bind(SocketAddr::from((Ipv6Addr::LOCALHOST, port))) {
        Ok(listener) => {
            listener
                .set_nonblocking(true)
                .map_err(|error| LoopbackError::NotOpened(error.to_string()))?;
            Ok(Some(listener))
        }
        Err(error) if error.kind() == ErrorKind::AddrNotAvailable => Ok(None),
        Err(error) => Err(not_bound(Some(port), &error)),
    }
}

fn not_bound(port: Option<u16>, error: &std::io::Error) -> LoopbackError {
    LoopbackError::NotOpened(match port {
        Some(port) if error.kind() == ErrorKind::AddrInUse => {
            format!("port {port} is in use, maybe by another app signing in")
        }
        Some(port) => format!("port {port}: {error}"),
        None => error.to_string(),
    })
}

/// One bound socket, waiting for the browser to arrive.
#[derive(Debug)]
struct BoundSocket {
    listener: TcpListener,
    ipv6_listener: Option<TcpListener>,
    port: u16,
    prefix: String,
    acknowledgement: String,
    state: Mutex<Option<String>>,
}

#[async_trait]
impl Loopback for BoundSocket {
    fn port(&self) -> u16 {
        self.port
    }

    fn expect_state(&self, state: &str) {
        *self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(state.to_owned());
    }

    async fn catch(&self, budget: Duration, cancel: &CancelToken) -> Result<String, LoopbackError> {
        let mut waited = Duration::ZERO;
        'waiting: loop {
            if cancel.is_cancelled() {
                return Err(LoopbackError::Cancelled);
            }
            for listener in std::iter::once(&self.listener).chain(self.ipv6_listener.iter()) {
                match listener.accept() {
                    Ok((stream, _)) => match self.answer(stream)? {
                        Caught::Redirect(target) => return Ok(target),
                        // Drain whatever else is queued before sleeping
                        // again: the redirect may be waiting behind it.
                        Caught::SomethingElse => continue 'waiting,
                    },
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {}
                    Err(error) => return Err(LoopbackError::Failed(error.to_string())),
                }
            }
            if waited >= budget {
                return Err(LoopbackError::TimedOut);
            }
            let step = POLL.min(budget - waited);
            sleep(step);
            waited += step;
        }
    }
}

/// What arrived on one accepted connection.
enum Caught {
    /// The redirect being waited for, with everything it carried.
    Redirect(String),
    /// Anything else, which the wait has to sit through rather than end on.
    SomethingElse,
}

impl BoundSocket {
    /// Reads one request and writes its reply.
    ///
    /// A browser opens speculative connections and asks for unrelated paths, so ending the wait
    /// on the first thing to arrive loses the redirect that follows it.
    fn answer(&self, mut stream: TcpStream) -> Result<Caught, LoopbackError> {
        let failed = |error: std::io::Error| LoopbackError::Failed(error.to_string());
        stream.set_nonblocking(false).map_err(failed)?;
        stream.set_read_timeout(Some(SILENCE)).map_err(failed)?;
        stream.set_write_timeout(Some(EXCHANGE_TIMEOUT)).map_err(failed)?;

        let deadline = Instant::now() + SILENCE;
        let mut request = Vec::new();
        let mut byte = [0_u8; 1];
        while request.len() < MAX_REQUEST_BYTES {
            if Instant::now() >= deadline {
                return Ok(Caught::SomethingElse);
            }
            match stream.read(&mut byte) {
                // A connection opened and closed without asking anything is
                // the speculative one a browser keeps in reserve.
                Ok(0) => return Ok(Caught::SomethingElse),
                Ok(_) => request.push(byte[0]),
                Err(error)
                    if matches!(
                        error.kind(),
                        ErrorKind::ConnectionReset | ErrorKind::WouldBlock | ErrorKind::TimedOut
                    ) =>
                {
                    return Ok(Caught::SomethingElse);
                }
                Err(error) => return Err(failed(error)),
            }
            if request.ends_with(b"\r\n\r\n") {
                break;
            }
        }

        let Some(target) = self.target_of(&request) else {
            Self::refuse(&mut stream);
            return Ok(Caught::SomethingElse);
        };
        let reply = format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n{}",
            self.acknowledgement.len(),
            self.acknowledgement
        );
        stream.write_all(reply.as_bytes()).map_err(failed)?;
        stream.flush().map_err(failed)?;
        Ok(Caught::Redirect(target))
    }

    /// Tells whoever asked for something else that it is not here.
    fn refuse(stream: &mut TcpStream) {
        const BODY: &str = "<!doctype html><title>Not found</title>Not found.";
        let reply = format!(
            "HTTP/1.1 404 Not Found\r\n\
             Content-Type: text/html; charset=utf-8\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n{BODY}",
            BODY.len()
        );
        let _ = stream.write_all(reply.as_bytes());
        let _ = stream.flush();
    }

    /// The target of the request, when the request is the one being waited for.
    fn target_of(&self, request: &[u8]) -> Option<String> {
        if request.len() >= MAX_REQUEST_BYTES {
            return None;
        }
        let text = std::str::from_utf8(request).ok()?;
        let line = text.split("\r\n").next()?;
        let rest = line.strip_prefix("GET ")?;
        let end = rest.find(' ')?;
        let target = &rest[..end];
        if !target.starts_with(&self.prefix) {
            return None;
        }
        if let Some(expected) = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_deref()
        {
            let query = &target[self.prefix.len()..];
            let carried = query.split('&').find_map(|pair| pair.strip_prefix("state="));
            if carried != Some(expected) {
                return None;
            }
        }
        Some(target.to_owned())
    }
}

#[cfg(test)]
mod tests;
