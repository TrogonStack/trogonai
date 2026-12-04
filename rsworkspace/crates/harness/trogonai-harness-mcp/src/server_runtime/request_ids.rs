//! Handing out the ids the runtime puts on the requests it sends.
//!
//! Every request needs an id the answer can be matched against, and the two
//! transports keep theirs in different places: a child process keeps its
//! counter on the dispatcher driving it, while an HTTP server keeps its own on
//! the server record, because there is nothing else that lasts between calls.
//!
//! The ceiling is the same either way. The wire writes ids as JSON numbers,
//! and the far side is entitled to read them as signed 64-bit integers, so an
//! id past that is not one both sides would agree about.

use crate::contract::McpTransport;
use crate::server_runtime::server::McpServer;
use crate::stdio::RequestError;

mod constants;
use constants::MAX_REQUEST_ID;

/// The next id for a request going over HTTP.
///
/// # Errors
///
/// Returns [`RequestError::RequestIdExhausted`] once every id the wire could
/// carry has been issued.
pub fn reserve_http_request_id(server: &mut McpServer) -> Result<u64, RequestError> {
    let request_id = server.http_next_request_id;
    if request_id > MAX_REQUEST_ID {
        return Err(RequestError::RequestIdExhausted);
    }
    server.http_next_request_id = request_id + 1;
    Ok(request_id)
}

/// The next id for a request about one of a server's features.
///
/// # Errors
///
/// Returns [`RequestError::ConnectionClosed`] when the child process this
/// would have gone to is gone, and [`RequestError::RequestIdExhausted`] when
/// there are no ids left.
pub fn next_feature_request_id(server: &mut McpServer) -> Result<u64, RequestError> {
    match server.config.transport {
        McpTransport::Stdio => server
            .connection
            .transport
            .stdio_mut()
            .ok_or(RequestError::ConnectionClosed)?
            .reserve_request_id(),
        McpTransport::Http | McpTransport::Sse => reserve_http_request_id(server),
    }
}

/// Where a run of HTTP requests takes its ids from.
///
/// A catalog fetch that pages walks the same server over and over, and takes
/// its ids from that server. A fetch made on behalf of a server that is not
/// yet part of the runtime has nowhere to keep a counter, so the caller holds
/// one for the length of the fetch.
///
/// Rust cannot hold that server twice, so the server is handed to [`HttpRequestIds::reserve`]
/// instead of being kept here; a run that counts for itself simply ignores it.
#[derive(Debug)]
pub enum HttpRequestIds<'call> {
    /// From the server being talked to.
    Server,
    /// From a counter the caller holds for this fetch alone.
    Local(&'call mut u64),
}

impl HttpRequestIds<'_> {
    /// The next id in the run.
    ///
    /// # Errors
    ///
    /// Returns [`RequestError::RequestIdExhausted`] once every id the wire
    /// could carry has been issued.
    pub fn reserve(&mut self, server: &mut McpServer) -> Result<u64, RequestError> {
        match self {
            Self::Server => reserve_http_request_id(server),
            Self::Local(next_request_id) => {
                let request_id = **next_request_id;
                **next_request_id = request_id.checked_add(1).ok_or(RequestError::RequestIdExhausted)?;
                Ok(request_id)
            }
        }
    }
}

#[cfg(test)]
mod tests;
