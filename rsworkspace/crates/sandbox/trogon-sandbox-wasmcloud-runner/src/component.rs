use std::cell::Cell;

use wit_bindgen::rt::async_support::spawn_local;

use crate::bindings::exports::wasi::http::handler::Guest;
use crate::bindings::trogonstack::sandbox_wasmcloud::capture;
use crate::bindings::wasi::cli::{environment, run};
use crate::bindings::wasi::http::types::{ErrorCode, Fields, Method, Request, Response};
use crate::bindings::{Component, wit_future, wit_stream};
use crate::constants::{TOKEN_ENV, TOKEN_HEADER};
use crate::decision::{Decision, decide};
use crate::exit_status::ExitStatus;
use crate::request_facts::RequestFacts;
use crate::run_response::RunResponse;

thread_local! {
    /// Set before the first await of the call that wins `/run`, so a concurrent
    /// second call in the same instance sees it.
    static SERVED: Cell<bool> = const { Cell::new(false) };
}

fn respond(status: u16, content_type: &str, body: Vec<u8>) -> Result<Response, ErrorCode> {
    let headers = Fields::from_list(&[("content-type".to_owned(), content_type.as_bytes().to_vec())])
        .map_err(|_| ErrorCode::InternalError(None))?;
    let (mut tx, rx) = wit_stream::new();
    let (_trailers_tx, trailers) = wit_future::new(|| Ok(None));
    let (response, _done) = Response::new(headers, Some(rx), trailers);
    let _ = response.set_status_code(status);
    spawn_local(async move {
        let _ = tx.write_all(body).await;
        drop(tx);
    });
    Ok(response)
}

fn expected_token() -> Option<Vec<u8>> {
    environment::get_environment()
        .into_iter()
        .find(|(name, _)| name == TOKEN_ENV)
        .map(|(_, value)| value.into_bytes())
}

/// The token header, only when it appears exactly once.
fn provided_token(request: &Request) -> Option<Vec<u8>> {
    let mut values = request.get_headers().get(TOKEN_HEADER);
    if values.len() == 1 { values.pop() } else { None }
}

impl Guest for Component {
    async fn handle(request: Request) -> Result<Response, ErrorCode> {
        let path = request.get_path_with_query().unwrap_or_default();
        let is_post = matches!(request.get_method(), Method::Post);
        let provided = provided_token(&request);
        drop(request);
        let expected = expected_token();

        let facts = RequestFacts {
            is_post,
            path: &path,
            provided_token: provided.as_deref(),
        };
        let decision = decide(&facts, expected.as_deref(), SERVED.get());
        match decision {
            Decision::NotFound => respond(decision.status(), "text/plain", b"not found\n".to_vec()),
            Decision::Forbidden => respond(decision.status(), "text/plain", b"forbidden\n".to_vec()),
            Decision::Conflict => respond(decision.status(), "text/plain", b"already served\n".to_vec()),
            Decision::Run => {
                SERVED.set(true);
                spawn_local(capture::serve());
                let exit = match run::run().await {
                    Ok(()) => ExitStatus::Ok,
                    Err(()) => ExitStatus::Err,
                };
                let captured = capture::take().await;
                let body = RunResponse {
                    exit,
                    stdout: &captured.stdout,
                    stderr: &captured.stderr,
                    stdout_truncated: captured.stdout_truncated,
                    stderr_truncated: captured.stderr_truncated,
                }
                .to_json();
                respond(decision.status(), "application/json", body.into_bytes())
            }
        }
    }
}
