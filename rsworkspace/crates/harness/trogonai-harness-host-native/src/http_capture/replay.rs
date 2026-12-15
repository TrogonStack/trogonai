use std::collections::{BTreeMap, VecDeque};
use std::io::{self, BufRead};
use std::pin::Pin;
use std::sync::Mutex;
use std::task::{Context, Poll};

use async_trait::async_trait;
use bytes::Bytes;
use futures_core::Stream;
use trogonai_harness_host::{HttpError, HttpRequest, HttpResponse, HttpTransport};

use super::records::{invalid, read_records};
use super::schema::{Event, Redaction};
use super::scrub::ScrubPolicy;

struct Exchange {
    request: Event,
    redaction: Redaction,
    response: Option<Result<Head, HttpError>>,
    body: VecDeque<Result<Bytes, HttpError>>,
    complete: bool,
}

struct Head {
    status: u16,
    headers: BTreeMap<String, String>,
}

/// A deterministic HTTP host with no network capability. Requests must match
/// the next recorded request before its response is consumed.
pub struct ReplayHttpTransport {
    exchanges: Mutex<VecDeque<Exchange>>,
    policy: ScrubPolicy,
}

impl ReplayHttpTransport {
    /// Loads and validates a complete sequenced JSONL recording.
    pub fn from_reader(reader: impl BufRead) -> io::Result<Self> {
        Self::with_policy(reader, ScrubPolicy::default())
    }

    /// Uses the export policy to normalize deployment-specific literals when
    /// matching requests against a scrubbed recording.
    pub fn with_policy(reader: impl BufRead, policy: ScrubPolicy) -> io::Result<Self> {
        let records = read_records(reader)?;
        let mut exchanges = BTreeMap::<u64, Exchange>::new();
        let mut order = Vec::new();
        for record in records {
            if let Event::Request { .. } = &record.event {
                if exchanges.contains_key(&record.request_index) {
                    return Err(invalid("duplicate request index"));
                }
                order.push(record.request_index);
                exchanges.insert(
                    record.request_index,
                    Exchange {
                        request: record.event,
                        redaction: record.redaction,
                        response: None,
                        body: VecDeque::new(),
                        complete: false,
                    },
                );
                continue;
            }
            let exchange = exchanges
                .get_mut(&record.request_index)
                .ok_or_else(|| invalid("event before request"))?;
            if exchange.complete {
                return Err(invalid("event after exchange completed"));
            }
            if record.redaction != exchange.redaction {
                return Err(invalid("mixed redaction levels in one exchange"));
            }
            match record.event {
                Event::Response { status, headers } if exchange.response.is_none() => {
                    if !(100..=599).contains(&status) {
                        return Err(invalid("invalid HTTP status"));
                    }
                    exchange.response = Some(Ok(Head { status, headers }));
                }
                Event::Chunk { payload } if matches!(exchange.response, Some(Ok(_))) => {
                    exchange.body.push_back(Ok(payload.bytes()?))
                }
                Event::BodyError { error } if matches!(exchange.response, Some(Ok(_))) => {
                    exchange.body.push_back(Err(error.into()))
                }
                Event::RequestError { error } if exchange.response.is_none() => {
                    exchange.response = Some(Err(error.into()));
                    exchange.complete = true;
                }
                Event::End if matches!(exchange.response, Some(Ok(_))) => exchange.complete = true,
                Event::Cancelled => {
                    if exchange.response.is_none() {
                        exchange.response = Some(Err(HttpError::Cancelled));
                    } else {
                        exchange.body.push_back(Err(HttpError::Cancelled));
                    }
                    exchange.complete = true;
                }
                _ => return Err(invalid("invalid exchange event order")),
            }
        }
        if exchanges.values().any(|exchange| !exchange.complete) {
            return Err(invalid("incomplete HTTP capture"));
        }
        Ok(Self {
            policy,
            exchanges: Mutex::new(
                order
                    .into_iter()
                    .map(|index| {
                        exchanges
                            .remove(&index)
                            .ok_or_else(|| invalid("HTTP capture repeats a request"))
                    })
                    .collect::<io::Result<_>>()?,
            ),
        })
    }

    /// Requests that have not yet matched a call to [`HttpTransport::send`].
    #[must_use]
    pub fn remaining_requests(&self) -> usize {
        self.exchanges.lock().unwrap_or_else(|error| error.into_inner()).len()
    }
}

fn matches_request(
    expected: &Event,
    request: &HttpRequest,
    redaction: Redaction,
    policy: &ScrubPolicy,
) -> io::Result<bool> {
    let mut actual = Event::request(request);
    if redaction == Redaction::Fixture {
        policy.scrub_request(&mut actual)?;
    }
    match (expected, actual) {
        (
            Event::Request {
                method,
                path,
                headers,
                redirects,
                body_present,
                payload,
            },
            Event::Request {
                method: actual_method,
                path: actual_path,
                headers: actual_headers,
                redirects: actual_redirects,
                body_present: actual_body_present,
                payload: actual_payload,
            },
        ) => Ok(method == &actual_method
            && path == &actual_path
            && redirects == &actual_redirects
            && body_present == &actual_body_present
            && payload.bytes()? == actual_payload.bytes()?
            && headers == &actual_headers),
        _ => Ok(false),
    }
}

#[async_trait]
impl HttpTransport for ReplayHttpTransport {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let mut exchanges = self.exchanges.lock().unwrap_or_else(|error| error.into_inner());
        let Some(next) = exchanges.front() else {
            return Err(HttpError::InvalidRequest("HTTP replay exhausted".into()));
        };
        if !matches_request(&next.request, &request, next.redaction, &self.policy)
            .map_err(|error| HttpError::InvalidRequest(error.to_string()))?
        {
            return Err(HttpError::InvalidRequest(
                "request does not match the next HTTP recording".into(),
            ));
        }
        let missing = || HttpError::InvalidRequest("HTTP recording has no response".into());
        let exchange = exchanges.pop_front().ok_or_else(missing)?;
        let head = exchange.response.ok_or_else(missing)??;
        Ok(HttpResponse {
            status: head.status,
            headers: head.headers,
            body: Box::pin(ReplayBody(exchange.body)),
        })
    }
}

struct ReplayBody(VecDeque<Result<Bytes, HttpError>>);

impl Stream for ReplayBody {
    type Item = Result<Bytes, HttpError>;
    fn poll_next(mut self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.0.pop_front())
    }
}
