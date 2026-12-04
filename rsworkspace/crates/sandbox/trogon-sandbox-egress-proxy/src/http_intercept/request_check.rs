//! The request checks of a connection, applied to each request read off it.

use std::sync::atomic::{AtomicBool, Ordering};

use tokio::io::{AsyncRead, AsyncWrite};
use trogon_sandbox_contract::{EgressViolationReason, Host, HttpMethod, RefusedRequest};

use super::{ParsedRequest, RequestGuard, expects_continue, request_framing};
use crate::framing::Framing;
use crate::refusal_error::RefusalError;
use crate::request_body::{RequestBody, StreamedBody};
use crate::request_decision::RequestDenial;
use crate::request_filter::{RequestDecision, RequestScheme, RequestView};

pub(super) enum Checked {
    Forward(Box<ParsedRequest>),
    Refuse(RefusalError),
    Deny(RequestDenial),
}

pub(super) async fn check_request<S>(
    mut request: ParsedRequest,
    stream: &mut S,
    buf: &mut Vec<u8>,
    guard: &RequestGuard,
) -> Checked
where
    S: AsyncRead + AsyncWrite + Unpin + Send,
{
    let Some(checks) = &guard.checks else {
        return Checked::Forward(Box::new(request));
    };
    let (Ok(host), Ok(method)) = (Host::new(guard.target.host()), HttpMethod::new(&request.method)) else {
        return Checked::Refuse(RefusalError::RequestDenied);
    };
    let chunked = matches!(request_framing(&request.headers), Ok(Framing::Chunked));
    let continued = AtomicBool::new(false);
    let query = request.target.split_once('?').map(|(_, query)| query);
    let (decision, slot) = match request.pending {
        Some(pending) => {
            let source = StreamedBody::new(
                &mut *stream,
                &mut *buf,
                pending.incoming,
                expects_continue(&request.headers),
                &continued,
            );
            checks
                .decide(&RequestView {
                    host: &host,
                    port: guard.target.port(),
                    method: &method,
                    path: &request.path,
                    query,
                    sni: guard.client_sni.as_deref(),
                    headers: &request.headers,
                    body: Some(RequestBody::streamed(&source)),
                    scheme: RequestScheme::Https,
                    forms: Some(&request.forms),
                })
                .await
        }
        None => {
            checks
                .decide(&RequestView {
                    host: &host,
                    port: guard.target.port(),
                    method: &method,
                    path: &request.path,
                    query,
                    sni: guard.client_sni.as_deref(),
                    headers: &request.headers,
                    body: Some(RequestBody::new(&request.raw[request.header_block_len..], chunked)),
                    scheme: RequestScheme::Https,
                    forms: Some(&request.forms),
                })
                .await
        }
    };
    if continued.load(Ordering::SeqCst)
        && let Some(pending) = request.pending.as_mut()
    {
        pending.continued = true;
    }
    let (reason, violation) = match &decision {
        RequestDecision::DenyWith(denial) => (denial.denial_reason().to_string(), denial.violation_reason()),
        _ => (
            RequestDenial::new().denial_reason().to_string(),
            EgressViolationReason::RequestDenied,
        ),
    };
    let denied = match decision {
        RequestDecision::Allow => {
            if let Some(slot) = slot {
                slot.commit();
            }
            return Checked::Forward(Box::new(request));
        }
        RequestDecision::AllowWith(allow) => {
            return match request.with_allow(&allow) {
                Ok(edited) => {
                    if let Some(slot) = slot {
                        slot.commit();
                    }
                    Checked::Forward(Box::new(edited))
                }
                Err(refusal) => Checked::Refuse(refusal),
            };
        }
        RequestDecision::DenyWith(denial) => Checked::Deny(denial),
        _ => Checked::Refuse(RefusalError::RequestDenied),
    };
    let port = guard.target.port();
    let authority = match port {
        443 => guard.target.host().to_string(),
        port => format!("{}:{port}", guard.target.host()),
    };
    let refused = RefusedRequest::new(
        &request.method,
        &format!("https://{authority}{}", request.target),
        &reason,
    );
    checks
        .report_denied(guard.target.host(), port, refused, violation)
        .await;
    denied
}
