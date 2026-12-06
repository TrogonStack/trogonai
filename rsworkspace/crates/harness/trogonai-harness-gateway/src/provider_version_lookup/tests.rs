use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures_executor::block_on;
use trogonai_harness_host::Tracer;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::http::{HttpError, HttpResponse};
use trogonai_harness_host::memory::{FixedClock, FixedTimer};

use super::*;

struct Scripted {
    status: u16,
    body: Vec<u8>,
    seen: Arc<Mutex<Vec<HttpRequest>>>,
}

impl Scripted {
    fn answering(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            body: body.into(),
            seen: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[async_trait]
impl HttpTransport for Scripted {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.seen.lock().expect("no panicking test").push(request);
        let chunks = self
            .body
            .chunks(7)
            .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
            .collect::<Vec<_>>();
        Ok(HttpResponse {
            status: self.status,
            headers: BTreeMap::new(),
            body: Box::pin(futures_util::stream::iter(chunks)),
        })
    }
}

#[test]
fn the_two_upstream_release_formats_are_parsed() {
    let codex = parse_response(Provider::Codex, r#"{"version":"0.153.1","name":"@openai/codex"}"#).expect("codex");
    assert_eq!(codex.as_str(), "0.153.1");
    let grok = parse_response(Provider::Grok, "1.0.13\n").expect("grok");
    assert_eq!(grok.as_str(), "1.0.13");
    assert_eq!(
        parse_response(Provider::Codex, r#"{"version":"bad"}"#),
        Err(ParseResponseError::InvalidVersion)
    );
    assert_eq!(
        parse_response(Provider::Grok, "1.0.13\nHeader: injected"),
        Err(ParseResponseError::InvalidVersion)
    );
}

#[test]
fn a_client_version_override_is_honoured_without_a_network_call() {
    let http = Scripted::answering(200, "{}");
    let cancel = CancelToken::new();
    let timer = FixedTimer::on(FixedClock::new());
    let tracer = Tracer::default();

    let version = block_on(resolve_online(
        &http,
        &timer,
        &cancel,
        Provider::Codex,
        ProviderVersionOverrides {
            client_version: Some("0.9.0"),
            version_url: None,
        },
        None,
        0,
        None,
        &tracer,
    ))
    .expect("override");

    assert_eq!(version.as_str(), "0.9.0");
    assert!(http.seen.lock().expect("no panicking test").is_empty());
}
