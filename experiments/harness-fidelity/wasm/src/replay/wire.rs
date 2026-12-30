//! Transport boundary for the configured Responses provider. The production
//! gateway owns request encoding and SSE decoding. Only the peer is scripted.
mod peer;
mod sorted;

use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use async_trait::async_trait;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use trogonai_harness_acp::prompt_seam::{PromptError, PromptHandles};
use trogonai_harness_config::Registry;
use trogonai_harness_contracts::provider::StreamProvider;
use trogonai_harness_gateway::{ConfiguredStreamProvider, ConfiguredStreamTiming, bundle};
use trogonai_harness_host::{
    Timer,
    http::{HttpError, HttpRequest, HttpResponse, HttpTransport, Method},
    memory::FixedClock,
};

const ORIGIN: &str = "https://fixture.invalid";
const PATH: &str = "/v1/responses";

// The gateway polls its deadline before the operation. Every scripted
// exchange is ready immediately, so polling a timer must not advance time.
struct ReplayTimer;

#[async_trait]
impl Timer for ReplayTimer {
    async fn sleep(&self, _duration: std::time::Duration) {
        std::future::pending().await
    }
}

pub fn registry(model: &str, context: u32, max_output: u32, vision: bool) -> Result<Registry> {
    Ok(Registry::parse(&json!({
        "loopback": {
            "protocol":"openai-responses",
            "base_url":format!("{ORIGIN}/v1"),
            "auth":{"type":"none"},
            "model_metadata":{
                (model): {
                    "context_window":context,
                    "max_output_tokens":max_output,
                    "supports_tool_use":true,
                    "supports_vision":vision,
                    "reasoning_efforts":["low","medium","high"]
                }
            }
        }
    }))?)
}

/// Embedded sessions lack a profile store. Select the same validated route
/// for prompt construction and the transport, including cache partitioning.
pub fn bind<T>(handles: &PromptHandles<T>, registry: &Registry) -> Result<(), PromptError> {
    let definition = registry.get("loopback").ok_or(PromptError::Unsupported)?;
    let provider = bundle(&definition.provider_spec()).provider_id();
    let mut connection = handles.connection.borrow_mut();
    connection.configured_providers = registry.clone();
    connection.provider = provider;
    handles.session.settings_mut().provider = provider;
    Ok(())
}

#[derive(Clone)]
pub struct Replay(Arc<Mutex<Exchange>>);

struct Exchange {
    script: Vec<Value>,
    index: usize,
    budget: bool,
    live: bool,
    requests: Vec<Value>,
}

impl Replay {
    pub fn new(script: Vec<Value>, offset: usize, budget: bool, live: bool) -> Self {
        Self(Arc::new(Mutex::new(Exchange {
            script,
            index: offset,
            budget,
            live,
            requests: vec![],
        })))
    }

    pub fn requests(&self) -> Vec<Value> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .requests
            .clone()
    }

    pub fn consumed(&self) -> usize {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).index
    }

    pub fn provider(
        &self,
        model: &str,
        context: u32,
        max_output: u32,
        vision: bool,
    ) -> Result<Arc<dyn StreamProvider>> {
        let registry = registry(model, context, max_output, vision)?;
        let definition = registry.get("loopback").context("missing fixture route")?;
        let clock = FixedClock::new();
        Ok(Arc::new(ConfiguredStreamProvider::new(
            bundle(&definition.provider_spec()),
            self.clone(),
            None,
            ConfiguredStreamTiming::new(Arc::new(clock), Arc::new(ReplayTimer)),
        )))
    }
}

#[async_trait]
impl HttpTransport for Replay {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let invalid = || HttpError::InvalidRequest("expected a fixture Responses stream".into());
        let path = request.url.strip_prefix(ORIGIN).ok_or_else(invalid)?;
        if request.method != Method::Post
            || path != PATH
            || request.headers.contains_key("authorization")
        {
            return Err(invalid());
        }
        let mut body: Value = serde_json::from_slice(request.body.as_deref().ok_or_else(invalid)?)
            .map_err(|_| invalid())?;
        let model = body["model"].as_str().ok_or_else(invalid)?.to_owned();
        if body["stream"] != true {
            return Err(invalid());
        }
        let mut exchange = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let capture = if exchange.budget {
            let sha = Sha256::digest(sorted::encode(&mut body, true));
            let count = body["input"].as_array().ok_or_else(invalid)?.len();
            body.as_object_mut().ok_or_else(invalid)?.remove("input");
            json!({"path":path, "body_sha256":hex::encode(sha), "input_count":count, "body":body})
        } else {
            json!({"path":path, "body":body})
        };
        exchange.requests.push(capture);
        let index = exchange.index;
        if exchange.live {
            #[cfg(feature = "hosted")]
            if index == 0 {
                exchange.index += 1;
                let data = crate::trogon::trial::host_io::post(
                    request.body.as_deref().ok_or_else(invalid)?,
                );
                if data.is_empty() || data.len() > 2_097_152 {
                    return Err(invalid());
                }
                return Ok(HttpResponse {
                    status: 200,
                    headers: [("content-type".into(), "text/event-stream".into())].into(),
                    body: Box::pin(futures_util::stream::once(async move { Ok(data.into()) })),
                });
            }
            return Err(invalid());
        }
        let Some(reply) = exchange.script.get(index) else {
            return Ok(peer::exhausted());
        };
        let response = peer::response(index, reply, &model)?;
        exchange.index += 1;
        Ok(response)
    }
}
