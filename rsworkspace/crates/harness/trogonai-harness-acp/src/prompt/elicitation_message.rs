//! What a client is shown when an MCP server asks the person a question.

use trogonai_harness_mcp::elicitation::{Error, Mode, Request};

mod constants;
use constants::UNKNOWN_HOST;

/// The message a client shows for one elicitation, attributed to its server.
///
/// # Errors
///
/// Returns [`Error::UnsupportedMode`] when the request asks for neither a form
/// nor a URL.
pub fn acp_elicitation_message(server_name: &str, request: &Request) -> Result<String, Error> {
    match request.mode {
        Mode::Form => Ok(format!(
            "Trogonai received a form request from MCP server {server_name}. {}",
            request.message
        )),
        Mode::Url => {
            let host = request.url_host.as_deref().unwrap_or(UNKNOWN_HOST);
            Ok(format!(
                "Trogonai received a URL request from MCP server {server_name} for host {host}. {}",
                request.message
            ))
        }
        Mode::Unknown => Err(Error::UnsupportedMode),
    }
}

#[cfg(test)]
mod tests;
