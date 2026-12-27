use super::*;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, request::Parts};
use futures_util::{StreamExt, stream};
use input::one;
use trogon_connector_relay::TransportLimits;
use trogonai_harness_host::http::ResponseBody;

fn invocation_id(headers: &HeaderMap) -> Result<Uuid, StatusCode> {
    if !headers.contains_key("idempotency-key") {
        return Ok(Uuid::new_v4());
    }
    let raw = one(headers, "idempotency-key").ok_or(StatusCode::BAD_REQUEST)?;
    Uuid::parse_str(raw)
        .ok()
        .filter(|id| !id.is_nil() && id.to_string() == raw)
        .ok_or(StatusCode::BAD_REQUEST)
}

impl<W: Account, L: SessionAdmissionLease + 'static> Client<W, L> {
    fn account(&self, parts: &Parts) -> Result<(&Slot<W, L>, NativeTarget), StatusCode> {
        let headers = &parts.headers;
        let invalid = StatusCode::BAD_REQUEST;
        let id = invocation_id(headers)?;
        let fields = ["x-trogon-project", "x-trogon-connection", "x-trogon-revision"];
        let (key, revision) = if fields.iter().any(|name| headers.contains_key(*name)) {
            let [project, connection, revision] = fields.map(|name| one(headers, name));
            let raw = revision.ok_or(invalid)?;
            let number = raw.parse::<u64>().map_err(|_| invalid)?;
            if number == 0 || raw != number.to_string() {
                return Err(invalid);
            }
            (
                (
                    project.ok_or(invalid)?.to_owned(),
                    connection.ok_or(invalid)?.to_owned(),
                ),
                Some(number),
            )
        } else {
            // Never pick a different account because another slot became unavailable.
            if self.turns.slots.len() != 1 {
                return Err(invalid);
            }
            (self.turns.slots.keys().next().ok_or(invalid)?.clone(), None)
        };
        let slot = self.turns.slots.get(&key).ok_or(StatusCode::FORBIDDEN)?;
        slot.live.require_live().map_err(|_| StatusCode::FORBIDDEN)?;
        Ok((
            slot,
            NativeTarget {
                project: key.0,
                connection: key.1,
                revision,
                id,
                observe_responses: parts.extensions.get::<ObserveResponses>().map(|observer| observer.0),
            },
        ))
    }

    pub(super) async fn forward(
        &self,
        parts: Parts,
        body: Body,
        decision_pin: Option<&str>,
    ) -> Result<HttpResponse, StatusCode> {
        let auth = &self.identity;
        let (slot, target) = self.account(&parts)?;
        let permit = auth.readers.try_acquire().map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        let limit = TransportLimits::platform().max_request_content;
        let bytes = timeout(READ_TIMEOUT, to_bytes(body, limit))
            .await
            .map_err(|_| StatusCode::REQUEST_TIMEOUT)?
            .map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        let capture = decision_pin.map(|pin| (pin, bytes.clone()));
        let request = native_input::parse(&parts, &auth.authority, bytes)?;
        drop(parts);
        drop(permit);
        let lifetime = Lifetime {
            stopped: self.turns.stopped.clone(),
            live: slot.live.clone(),
            deadline: auth
                .expires
                .min(slot.live.deadline())
                .min(Instant::now() + REQUEST_TIMEOUT),
        };
        let worker = slot
            .worker
            .clone()
            .try_lock_owned()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        if !worker.accepts(&request.model) {
            return Err(StatusCode::FORBIDDEN);
        }
        let request_id = target.id;
        let capture = capture.map(|(pin, body)| (pin, body, request.model.clone()));
        let reply = lifetime
            .run(worker.native(&auth.caller, target, request))
            .await?
            .map_err(|error| match error {
                TurnError::Denied => StatusCode::FORBIDDEN,
                TurnError::Invalid => StatusCode::BAD_REQUEST,
                _ => StatusCode::BAD_GATEWAY,
            })?;
        let (status, content_type, body, decision) = match reply {
            NativeReply::Finite {
                status,
                content_type,
                body,
            } => (status, content_type, Body::from(body), None),
            NativeReply::Stream(stream) => (
                StatusCode::OK,
                HeaderValue::from_static("text/event-stream"),
                forward_stream(stream, worker, lifetime),
                capture.map(|(pin, body, model)| DecisionRequest::new(body, model, request_id, pin, &auth.caller)),
            ),
        };
        let mut response = (
            status,
            [("cache-control", "no-store"), ("x-should-retry", "false")],
            [("content-type", content_type)],
            body,
        )
            .into_response();
        if matches!(auth.standalone, Some((PersonalProtocol::Responses, _))) {
            if let Some(decision) = decision {
                response.extensions_mut().insert(decision);
            }
            let invocation = crate::provider_connection::validation::session::responses_invocation_id(request_id);
            response
                .extensions_mut()
                .insert(InvocationReference::from_invocation(invocation));
            response
                .headers_mut()
                .insert("x-trogonai-upstream", HeaderValue::from_static("1"));
        }
        Ok(response)
    }
}

struct Lifetime<L> {
    stopped: CancellationToken,
    live: Arc<L>,
    deadline: Instant,
}

impl<L: SessionAdmissionLease> Lifetime<L> {
    fn check(&self) -> Result<(), StatusCode> {
        if self.stopped.is_cancelled() || self.live.require_live().is_err() {
            return Err(StatusCode::FORBIDDEN);
        }
        if Instant::now() >= self.deadline {
            return Err(StatusCode::GATEWAY_TIMEOUT);
        }
        Ok(())
    }

    async fn run<T>(&self, work: impl Future<Output = T>) -> Result<T, StatusCode> {
        self.check()?;
        let value = tokio::select! {
            biased;
            () = self.stopped.cancelled() => return Err(StatusCode::FORBIDDEN),
            () = self.live.withdrawn() => return Err(StatusCode::FORBIDDEN),
            () = sleep_until(self.deadline.into()) => return Err(StatusCode::GATEWAY_TIMEOUT),
            result = work => result,
        };
        self.check()?;
        Ok(value)
    }
}

// A closed channel alone cannot distinguish a clean EOF from withdrawal,
// timeout or a truncated provider response. Only explicit EOF ends the body.
fn forward_stream<W: Account, L: SessionAdmissionLease + 'static>(
    mut body: ResponseBody,
    worker: tokio::sync::OwnedMutexGuard<W>,
    lifetime: Lifetime<L>,
) -> Body {
    let (tx, rx) = mpsc::channel::<Option<Bytes>>(1);
    let task = AbortOnDropHandle::new(tokio::spawn(async move {
        let pump = async {
            while let Some(chunk) = body.next().await {
                tx.send(Some(chunk.ok()?)).await.ok()?;
            }
            tx.reserve().await.ok()
        };
        if let Ok(Some(eof)) = lifetime.run(pump).await {
            // A client may submit its next tool result as soon as it sees EOF.
            drop(worker);
            eof.send(None);
        }
    }));
    Body::from_stream(stream::try_unfold((rx, task), |(mut rx, task)| async move {
        let next = rx.recv().await.ok_or(std::io::ErrorKind::UnexpectedEof)?;
        Ok::<_, std::io::Error>(next.map(|bytes| (bytes, (rx, task))))
    }))
}
