//! What each reviewed row must put on the wire, and a complete provider reply.
//! Expected requests are written out here so a driver encoder cannot vouch for itself.

use axum::http::{Uri, header::ACCEPT};
use serde_json::{Value, json};
use trogon_session_plan::wire::plan::ModelDriverRef;

use super::super::super::issuer::{
    Endpoint,
    tests::{fixture_credential_header, fixture_host, fixture_model},
};
use super::{ProviderProtocol, SessionCustody, anthropic, bedrock, chat_completions, google, plan};
use crate::provider_connection::google_vertex;
use crate::provider_connection::{messages, validation::constants::OPENAI_RESPONSES_URI};

/// The rows that share one grant lifecycle. OpenAI Responses keeps its own, longer scenario.
pub(super) const REVIEWED: [Endpoint; 6] = [
    Endpoint::OpenAiChatCompletions,
    Endpoint::AnthropicMessages,
    Endpoint::GoogleGemini,
    Endpoint::GoogleVertex,
    Endpoint::BedrockEast,
    Endpoint::BedrockEastInvokeModel,
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct ProviderWire(pub(super) Endpoint);

impl ProviderWire {
    pub(super) fn for_driver(driver: &ModelDriverRef) -> Self {
        let endpoint = REVIEWED
            .into_iter()
            .chain([Endpoint::OpenAi])
            .find(|endpoint| driver.driver_id.as_deref() == Some(plan::driver_name(Self(*endpoint).protocol())))
            .unwrap();
        Self(endpoint)
    }

    /// The Session contracts generate their own copy of the protocol vocabulary.
    pub(super) fn protocol(self) -> ProviderProtocol {
        match self.0 {
            Endpoint::OpenAi => ProviderProtocol::OpenaiResponses,
            Endpoint::OpenAiChatCompletions => ProviderProtocol::OpenaiChatCompletions,
            Endpoint::AnthropicMessages => ProviderProtocol::AnthropicMessages,
            Endpoint::GoogleGemini => ProviderProtocol::GeminiGenerateContent,
            Endpoint::GoogleVertex => ProviderProtocol::GoogleGenerateContent,
            Endpoint::BedrockEast => ProviderProtocol::BedrockConverse,
            Endpoint::BedrockEastInvokeModel => ProviderProtocol::BedrockModelInvoke,
        }
    }

    pub(super) fn host(self) -> &'static str {
        fixture_host(self.0)
    }

    pub(super) fn model(self) -> &'static str {
        fixture_model(self.0)
    }

    pub(super) fn model_name(self) -> String {
        format!("{}/{}", self.0.provider_id(), self.model())
    }

    pub(super) fn uri(self) -> Uri {
        Uri::from_static(match self.0 {
            Endpoint::OpenAi => OPENAI_RESPONSES_URI,
            Endpoint::OpenAiChatCompletions => "https://api.openai.com/v1/chat/completions",
            Endpoint::AnthropicMessages => "https://api.anthropic.com/v1/messages",
            Endpoint::GoogleGemini => {
                "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent"
            }
            Endpoint::GoogleVertex => {
                "https://us-central1-aiplatform.googleapis.com/v1/projects/straw-hat-platform-staging/locations/us-central1/publishers/google/models/gemini-2.5-flash:generateContent"
            }
            Endpoint::BedrockEast => {
                "https://bedrock-runtime.us-east-1.amazonaws.com/model/amazon.nova-micro-v1%3A0/converse"
            }
            Endpoint::BedrockEastInvokeModel => {
                "https://bedrock-runtime.us-east-1.amazonaws.com/model/amazon.nova-micro-v1%3A0/invoke"
            }
        })
    }

    /// The bytes a supervisor signs for one text turn.
    pub(super) fn body(self, text: &str) -> Vec<u8> {
        let model = self.model();
        match self.0 {
            Endpoint::OpenAi => serde_json::to_vec(&self.expected(text)),
            Endpoint::OpenAiChatCompletions => chat_completions::request_body(
                model,
                text,
                4096,
                chat_completions::OutputLimitField::MaxCompletionTokens,
            ),
            Endpoint::AnthropicMessages => messages::encode(model, text, true),
            Endpoint::GoogleGemini => google::request_body(text, 4096),
            Endpoint::GoogleVertex => google_vertex::request_body(text, 4096),
            Endpoint::BedrockEast => bedrock::request_body(text, 4096),
            Endpoint::BedrockEastInvokeModel => bedrock::invoke_request_body(text, 4096),
        }
        .unwrap()
    }

    pub(super) fn expected(self, text: &str) -> Value {
        let model = self.model();
        match self.0 {
            Endpoint::OpenAi => {
                json!({"model":model,"stream":true,"input":text,"store":false,"max_output_tokens":4096})
            }
            Endpoint::OpenAiChatCompletions => json!({
                "model":model,"messages":[{"role":"user","content":text}],"stream":true,
                "max_completion_tokens":4096,"stream_options":{"include_usage":true}
            }),
            Endpoint::AnthropicMessages => json!({
                "model":model,"messages":[{"role":"user","content":text}],"stream":true,"max_tokens":4096
            }),
            Endpoint::GoogleGemini => json!({
                "contents":[{"role":"user","parts":[{"text":text}]}],"generationConfig":{"maxOutputTokens":4096}
            }),
            Endpoint::GoogleVertex => json!({
                "contents":[{"role":"user","parts":[{"text":text}]}],"generationConfig":{"maxOutputTokens":4096}
            }),
            Endpoint::BedrockEast => json!({
                "messages":[{"role":"user","content":[{"text":text}]}],"inferenceConfig":{"maxTokens":4096}
            }),
            Endpoint::BedrockEastInvokeModel => json!({
                "schemaVersion":"messages-v1",
                "messages":[{"role":"user","content":[{"text":text}]}],"inferenceConfig":{"maxTokens":4096}
            }),
        }
    }

    /// Finite rows expose text only after the whole reply has been checked.
    pub(super) fn streams(self) -> bool {
        match self.0 {
            Endpoint::OpenAi | Endpoint::OpenAiChatCompletions | Endpoint::AnthropicMessages => true,
            Endpoint::GoogleGemini
            | Endpoint::GoogleVertex
            | Endpoint::BedrockEast
            | Endpoint::BedrockEastInvokeModel => false,
        }
    }

    fn media(self) -> &'static str {
        if self.streams() {
            "text/event-stream"
        } else {
            "application/json"
        }
    }

    pub(super) fn assert_request(self, headers: &[u8], body: &[u8], text: &str, custody: &SessionCustody) {
        let uri = self.uri();
        let line = format!("POST {} HTTP/1.1\r\n", uri.path());
        assert!(headers.starts_with(line.as_bytes()));
        let headers = std::str::from_utf8(headers).unwrap();
        let values = |key: &str| {
            headers
                .lines()
                .filter_map(|line| line.split_once(':'))
                .filter(|(name, _)| name.eq_ignore_ascii_case(key))
                .map(|(_, value)| value.trim())
                .collect::<Vec<_>>()
        };
        assert_eq!(values("host"), [self.host()]);
        assert_eq!(values(ACCEPT.as_str()), [self.media()]);
        let version: &[&str] = if self.0 == Endpoint::AnthropicMessages {
            &[anthropic::VERSION]
        } else {
            &[]
        };
        assert_eq!(values("anthropic-version"), version);
        // The key travels once, in the row's own header, and in no other scheme's header.
        let (credential, prefix) = fixture_credential_header(self.0);
        for name in ["authorization", "x-api-key", "x-goog-api-key", "cf-aig-authorization"] {
            let present = values(name);
            if name == credential {
                let [value] = present.as_slice() else {
                    panic!("expected one {name} header");
                };
                assert!(value.strip_prefix(prefix).is_some_and(|key| custody.matches(key)));
            } else {
                assert!(present.is_empty(), "{name}");
            }
        }
        assert_eq!(serde_json::from_slice::<Value>(body).unwrap(), self.expected(text));
    }

    /// Where the first text ends in a reply. A finite row is cut before its text, so the
    /// head carries no readable answer.
    pub(super) fn first_text_end(self, reply: &[u8]) -> usize {
        let find = |from: usize, needle: &[u8]| {
            from + reply[from..]
                .windows(needle.len())
                .position(|window| window == needle)
                .unwrap()
        };
        let text = find(0, b"\"hi");
        if self.streams() { find(text, b"\n\n") + 2 } else { text }
    }

    /// A complete reply that starts with `hi`, reports 3 input tokens and `tokens` output tokens.
    pub(super) fn reply(self, suffix: &str, tokens: u32) -> Vec<u8> {
        let model = self.model();
        let body = match self.0 {
            Endpoint::OpenAi => {
                let delta = |text: &str| json!({"type":"response.output_text.delta","delta":text});
                let mut events = vec![delta("hi")];
                events.extend((!suffix.is_empty()).then(|| delta(suffix)));
                events.push(json!({
                    "type":"response.completed",
                    "response":{"status":"completed","usage":{"input_tokens":3,"output_tokens":tokens},"model":model}
                }));
                events.iter().map(|event| format!("data: {event}\n\n")).collect()
            }
            Endpoint::OpenAiChatCompletions => {
                let chunk = |choices: Value| json!({"id":"chatcmpl-fixture","object":"chat.completion.chunk","model":model,"choices":choices});
                let delta = |text: &str| chunk(json!([{"index":0,"delta":{"content":text},"finish_reason":null}]));
                let mut events = vec![delta("hi")];
                events.extend((!suffix.is_empty()).then(|| delta(suffix)));
                events.push(chunk(json!([{"index":0,"delta":{},"finish_reason":"stop"}])));
                let mut usage = chunk(json!([]));
                usage["usage"] = json!({"prompt_tokens":3,"completion_tokens":tokens,"total_tokens":tokens + 3});
                events.push(usage);
                let frames: String = events.iter().map(|event| format!("data: {event}\n\n")).collect();
                frames + "data: [DONE]\n\n"
            }
            Endpoint::AnthropicMessages => {
                let delta = |text: &str| json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}});
                let mut events = vec![
                    json!({"type":"message_start","message":{
                        "id":"msg_fixture","type":"message","role":"assistant","model":model,"content":[],
                        "stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":3,"output_tokens":1}
                    }}),
                    json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
                    delta("hi"),
                ];
                events.extend((!suffix.is_empty()).then(|| delta(suffix)));
                events.extend([
                    json!({"type":"content_block_stop","index":0}),
                    json!({
                        "type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},
                        "usage":{"output_tokens":tokens}
                    }),
                    json!({"type":"message_stop"}),
                ]);
                events
                    .iter()
                    .map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap()))
                    .collect()
            }
            Endpoint::GoogleGemini => json!({
                "candidates":[{
                    "content":{"role":"model","parts":[{"text":format!("hi{suffix}")}]},"finishReason":"STOP"
                }],
                "usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":tokens,"totalTokenCount":tokens + 3}
            })
            .to_string(),
            Endpoint::GoogleVertex => json!({
                "modelVersion":model,
                "candidates":[{
                    "content":{"role":"model","parts":[{"text":format!("hi{suffix}")}]},"finishReason":"STOP"
                }],
                "usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":tokens,"totalTokenCount":tokens + 3}
            })
            .to_string(),
            Endpoint::BedrockEast | Endpoint::BedrockEastInvokeModel => json!({
                "output":{"message":{"role":"assistant","content":[{"text":format!("hi{suffix}")}]}},
                "stopReason":"end_turn","usage":{"inputTokens":3,"outputTokens":tokens,"totalTokens":tokens + 3}
            })
            .to_string(),
        };
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {}\r\nContent-Length: {}\r\n\r\n{body}",
            self.media(),
            body.len()
        )
        .into_bytes()
    }
}
