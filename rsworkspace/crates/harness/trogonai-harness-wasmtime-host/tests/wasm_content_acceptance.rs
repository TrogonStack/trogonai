//! Built core/embed content and host credential boundary acceptance.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[path = "support/wasm_content_fixture.rs"]
mod content;
mod support;

use std::collections::BTreeSet;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use content::{ANSWER, FOLLOWUP, PARTIAL, PNG, PROMPT, REASONING, Scenario};
use serde_json::{Value, json};
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::{
    Disposition, EmbeddedImage, InlineImage, Observation, PermissionChoice, SessionEvent, TextOrigin, TokenCount,
    ToolOutcome, TurnOutcome,
};
use trogonai_harness_wasmtime_host::{HostState, core, core_linker, embed, embed_linker, engine, store};
use wasmtime::StoreContextMut;
use wasmtime::component::{Component, Source, StreamConsumer, StreamResult};
use wasmtime_wasi::WasiCtx;
use wasmtime_wasi::p2::pipe::MemoryOutputPipe;

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn built_embed_preserves_image_json_reasoning_exact_usage_and_retained_events() -> anyhow::Result<()> {
    typed(Scenario::Success).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_preserves_image_json_reasoning_exact_usage_and_retained_history() -> anyhow::Result<()> {
    acp(Scenario::Success).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn built_embed_roundtrips_host_rich_tool_content_and_structured_failure() -> anyhow::Result<()> {
    typed(Scenario::RichTool).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_roundtrips_host_rich_tool_content_and_structured_failure() -> anyhow::Result<()> {
    acp(Scenario::RichTool).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn built_embed_scrubs_a_provider_start_refusal_and_recovers_without_credential_replay() -> anyhow::Result<()> {
    typed(Scenario::StartRefusal).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_scrubs_a_provider_start_refusal_and_recovers_without_credential_replay() -> anyhow::Result<()> {
    acp(Scenario::StartRefusal).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn built_embed_scrubs_a_midstream_parser_failure_and_preserves_partial_output() -> anyhow::Result<()> {
    typed(Scenario::StreamFailure).await
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-core.wasm")]
#[tokio::test]
async fn built_core_scrubs_a_midstream_parser_failure_and_preserves_partial_output() -> anyhow::Result<()> {
    acp(Scenario::StreamFailure).await
}

async fn typed(scenario: Scenario) -> anyhow::Result<()> {
    let stderr = MemoryOutputPipe::new(128 * 1024);
    typed_observed(scenario, stderr.clone()).await.map_err(|error| {
        anyhow::anyhow!(
            "{error:#}; guest stderr: {}",
            String::from_utf8_lossy(&stderr.contents())
        )
    })
}

async fn typed_observed(scenario: Scenario, stderr: MemoryOutputPipe) -> anyhow::Result<()> {
    let engine = engine()?;
    let component = Component::from_file(
        &engine,
        support::required_component("trogonai-embed.wasm").expect("built embed required"),
    )?;
    let provider = content::Provider::new(scenario);
    let stores = content::stores();
    let scope = content::scope();
    let stdout = MemoryOutputPipe::new(256 * 1024);
    let wasi = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .stdout(stdout.clone())
        .stderr(stderr.clone())
        .build();
    let state = content::host(stores.clone(), scope.clone(), provider.clone(), wasi);
    let mut guest = store(&engine, state);
    let instance = embed::Embed::instantiate_async(&mut guest, &component, &embed_linker(&engine)?).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let resource = guest
        .run_concurrent(async |a| {
            agent
                .call_open(a, Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()))
                .await
        })
        .await??
        .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
    let session = guest
        .run_concurrent(async |a| agent.session().call_id(a, resource).await)
        .await??;
    let mut all = Vec::new();
    for (index, text) in [PROMPT, FOLLOWUP].into_iter().enumerate() {
        let id = format!("content-{index}");
        let images = if index == 0 {
            vec![EmbeddedImage::Inline(InlineImage {
                media_type: "image/png".into(),
                bytes: content::png(),
            })]
        } else {
            vec![]
        };
        let receipt = guest
            .run_concurrent(async |a| {
                agent
                    .session()
                    .call_prompt(a, resource, id.clone(), text.into(), images)
                    .await
            })
            .await??;
        assert_eq!(receipt.disposition, Disposition::Pending);
        let live = Arc::new(Mutex::new(Vec::new()));
        let needs_approval = scenario == Scenario::RichTool && index == 0;
        if needs_approval {
            let stream = guest
                .run_concurrent(async |a| agent.session().call_events(a, resource, None).await)
                .await??
                .map_err(|error| anyhow::anyhow!("live events: {error:?}"))?;
            stream.pipe(
                &mut guest,
                Collect {
                    events: live.clone(),
                    done: None,
                },
            )?;
        }
        let mut answered = BTreeSet::new();
        let receipt = tokio::time::timeout(
            Duration::from_secs(15),
            guest.run_concurrent(async |a| {
                loop {
                    let permissions: Vec<_> = live
                        .lock()
                        .unwrap()
                        .iter()
                        .filter_map(|event| {
                            if let Observation::PermissionRequested(request) = &event.event {
                                Some(request.request_id)
                            } else {
                                None
                            }
                        })
                        .collect();
                    for permission in permissions {
                        if answered.insert(permission) {
                            let result = agent
                                .session()
                                .call_respond_permission(
                                    a,
                                    resource,
                                    format!("approve-{permission}"),
                                    permission,
                                    PermissionChoice::AllowOnce,
                                )
                                .await?;
                            assert_eq!(result.disposition, Disposition::Accepted);
                        }
                    }
                    let receipt = agent.session().call_command_status(a, resource, id.clone()).await?;
                    if receipt.disposition != Disposition::Pending {
                        return Ok::<_, anyhow::Error>(receipt);
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }),
        )
        .await???;
        assert_eq!(answered.len(), if needs_approval { 2 } else { 0 });
        content::no_canary(format!("{receipt:?}").as_bytes());
        eprintln!("CONTENT typed turn {index} receipt: {receipt:?}");
        let succeeded = index == 1 || matches!(scenario, Scenario::Success | Scenario::RichTool);
        let after = all.last().map(|event: &SessionEvent| event.seq);
        let stream = guest
            .run_concurrent(async |a| agent.session().call_events(a, resource, after).await)
            .await??
            .map_err(|error| anyhow::anyhow!("events: {error:?}"))?;
        let events = Arc::new(Mutex::new(Vec::new()));
        let (done, wait) = tokio::sync::oneshot::channel();
        stream.pipe(
            &mut guest,
            Collect {
                events: events.clone(),
                done: Some(done),
            },
        )?;
        tokio::time::timeout(Duration::from_secs(15), guest.run_concurrent(async |_| wait.await)).await???;
        let events = std::mem::take(&mut *events.lock().unwrap());
        content::no_canary(format!("{events:?}").as_bytes());
        eprintln!("CONTENT typed turn {index} events: {events:#?}");
        assert!(!events.is_empty());
        if succeeded {
            assert_eq!(receipt.disposition, Disposition::Accepted);
            assert!(receipt.message.is_none());
        } else {
            // The provider failed the turn; the model refused nothing, so the
            // command fails at the runtime boundary and says why.
            assert_eq!(receipt.disposition, Disposition::Rejected, "{receipt:?}");
            assert!(
                receipt
                    .message
                    .as_deref()
                    .is_some_and(|message| message.contains("model provider")),
                "{receipt:?}"
            );
        }
        if scenario == Scenario::RichTool && index == 0 {
            assert!(events.iter().any(|event| matches!(&event.event, Observation::ToolFinished(result) if result.call_id == "rich-ok" && result.outcome == ToolOutcome::Completed)));
            assert!(events.iter().any(|event| matches!(&event.event, Observation::ToolFinished(result) if result.call_id == "rich-error" && result.outcome == ToolOutcome::Failed)));
        }
        let text: String = events
            .iter()
            .filter_map(|event| match &event.event {
                Observation::TextChunk(chunk) if chunk.origin == TextOrigin::Assistant => Some(chunk.text.as_str()),
                _ => None,
            })
            .collect();
        if succeeded {
            assert_eq!(text, ANSWER);
            assert_eq!(
                serde_json::from_str::<Value>(&text)?,
                serde_json::from_str::<Value>(ANSWER)?
            );
            let reasoning: String = events
                .iter()
                .filter_map(|event| match &event.event {
                    Observation::ReasoningChunk(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(reasoning, REASONING);
            assert!(events.iter().any(|event| matches!(event.event,
                Observation::TokenUsage(usage) if matches!(usage.input, TokenCount::Exact(17)) && matches!(usage.output, TokenCount::Exact(9)))));
            assert_eq!(
                events
                    .iter()
                    .filter(|event| matches!(event.event, Observation::TurnFinished(_)))
                    .count(),
                1
            );
            assert!(matches!(
                events.last().map(|event| &event.event),
                Some(Observation::TurnFinished(TurnOutcome::Completed))
            ));
        } else {
            assert_eq!(
                text,
                if scenario == Scenario::StreamFailure {
                    PARTIAL
                } else {
                    ""
                }
            );
            assert!(
                events
                    .iter()
                    .any(|event| matches!(&event.event, Observation::Error(message) if !message.is_empty()))
            );
            assert!(matches!(
                events.last().map(|event| &event.event),
                Some(Observation::TurnFinished(TurnOutcome::Failed))
            ));
            assert!(!events.iter().any(|event| matches!(event.event, Observation::TokenUsage(usage) if matches!(usage.output, TokenCount::Exact(9)))));
        }
        all.extend(events);
        for (position, event) in all.iter().enumerate() {
            assert_eq!(event.seq, position as u64 + 1);
            assert_eq!(event.protocol_version, 1);
            assert_eq!(event.session_id, session);
            assert!(event.turn_id > 0);
        }
        let persisted = content::saved(&stores, &scope, &session, &[PROMPT, FOLLOWUP][..=index]).await?;
        let completed = if matches!(scenario, Scenario::Success | Scenario::RichTool) {
            index as u64 + 1
        } else {
            index as u64
        };
        assert_eq!(persisted.total_input_tokens, completed * 17);
        assert_eq!(persisted.total_output_tokens, completed * 9);
    }
    let replay = guest
        .run_concurrent(async |a| agent.session().call_events(a, resource, None).await)
        .await??
        .map_err(|error| anyhow::anyhow!("replay: {error:?}"))?;
    let events = Arc::new(Mutex::new(Vec::new()));
    let (done, wait) = tokio::sync::oneshot::channel();
    replay.pipe(
        &mut guest,
        Collect {
            events: events.clone(),
            done: Some(done),
        },
    )?;
    tokio::time::timeout(Duration::from_secs(15), guest.run_concurrent(async |_| wait.await)).await???;
    assert_eq!(format!("{:?}", *events.lock().unwrap()), format!("{all:?}"));
    resource.resource_drop_async(&mut guest).await?;
    content::no_canary(&stdout.contents());
    content::no_canary(&stderr.contents());
    drop(guest);
    assert_eq!(
        Arc::strong_count(&provider),
        1,
        "guest retained its provider after resource drop"
    );
    provider.assert_requests(scenario);
    Ok(())
}

async fn acp(scenario: Scenario) -> anyhow::Result<()> {
    let stderr = MemoryOutputPipe::new(128 * 1024);
    acp_observed(scenario, stderr.clone()).await.map_err(|error| {
        anyhow::anyhow!(
            "{error:#}; guest stderr: {}",
            String::from_utf8_lossy(&stderr.contents())
        )
    })
}

async fn acp_observed(scenario: Scenario, stderr: MemoryOutputPipe) -> anyhow::Result<()> {
    let engine = engine()?;
    let component = Component::from_file(
        &engine,
        support::required_component("trogonai-core.wasm").expect("built core required"),
    )?;
    let provider = content::Provider::new(scenario);
    let stores = content::stores();
    let scope = content::scope();
    let input = content::Input::default();
    let stdout = MemoryOutputPipe::new(512 * 1024);
    let wasi = WasiCtx::builder()
        .env("HOME", "/home/trogonai")
        .stdin(input.clone())
        .stdout(stdout.clone())
        .stderr(stderr.clone())
        .build();
    let mut guest = store(
        &engine,
        content::host(stores.clone(), scope.clone(), provider.clone(), wasi),
    );
    let instance = core::Core::instantiate_async(&mut guest, &component, &core_linker(&engine)?).await?;
    let lifecycle = instance.trogonstack_trogonai_core_lifecycle();
    guest
        .run_concurrent(async |a| {
            lifecycle
                .call_initialize(
                    a,
                    core::exports::trogonstack::trogonai::core_lifecycle::Initialization {
                        configuration: Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()),
                    },
                )
                .await
        })
        .await??
        .map_err(|error| anyhow::anyhow!("initialize: {error:?}"))?;
    let run = async {
        guest
            .run_concurrent(async |a| lifecycle.call_run(a).await)
            .await??
            .map_err(|error| anyhow::anyhow!("core run: {error:?}"))
    };
    let client = async {
        let result = async {
            input.send(json!({"jsonrpc":"2.0","id":"initialize","method":"initialize","params":{"protocolVersion":1}}));
            content::wait(&input, &stdout, "initialize").await?;
            input.send(json!({"jsonrpc":"2.0","id":"new","method":"session/new","params":{}}));
            let frames = content::wait(&input, &stdout, "new").await?;
            let session = content::response(&frames, "new")["result"]["sessionId"].as_str().expect("session id").to_owned();
            for (index, text) in [PROMPT, FOLLOWUP].into_iter().enumerate() {
                let before = content::frames(&stdout)?.len();
                let id = format!("content-{index}");
                let mut prompt = vec![json!({"type":"text","text":text})];
                if index == 0 { prompt.push(json!({"type":"image","mimeType":"image/png","data":PNG})); }
                input.send(json!({"jsonrpc":"2.0","id":id,"method":"session/prompt","params":{"sessionId":session,"prompt":prompt}}));
                let frames = content::wait(&input, &stdout, &id).await?;
                eprintln!("CONTENT core turn {index} frames: {:#?}", &frames[before..]);
                let result = content::response(&frames, &id);
                let succeeded = index == 1 || matches!(scenario, Scenario::Success | Scenario::RichTool);
                if succeeded {
                    assert_eq!(result["result"]["stopReason"], "end_turn");
                    assert_eq!(acp_text(&frames[before..], "agent_message_chunk"), ANSWER);
                    assert_eq!(acp_text(&frames[before..], "agent_thought_chunk"), REASONING);
                } else {
                    // The provider failed the turn; the model refused nothing.
                    let failure = &result["error"]["data"]["code"];
                    assert!(
                        failure.as_str().is_some_and(|code| code.starts_with("PROVIDER_")),
                        "a provider failure answers the prompt with a provider error, not a refusal: {result}"
                    );
                    let displayed = acp_text(&frames[before..], "agent_message_chunk");
                    if scenario == Scenario::StreamFailure {
                        assert_eq!(displayed, PARTIAL);
                    } else {
                        assert!(displayed.contains("HTTP 400"));
                        assert!(displayed.contains("fixture request refused"));
                        assert!(!displayed.contains(ANSWER));
                    }
                }
                let persisted = content::saved(&stores, &scope, &session, &[PROMPT, FOLLOWUP][..=index]).await?;
                let completed = if matches!(scenario, Scenario::Success | Scenario::RichTool) { index as u64 + 1 } else { index as u64 };
                assert_eq!(persisted.total_input_tokens, completed * 17);
                assert_eq!(persisted.total_output_tokens, completed * 9);
                if succeeded {
                    assert!(persisted.history.turns().iter().any(|turn| turn.assistant_text() == Some(ANSWER)));
                }
            }
            Ok::<_, anyhow::Error>(())
        }.await;
        input.close();
        result
    };
    tokio::time::timeout(Duration::from_secs(45), async { tokio::try_join!(run, client) }).await??;
    assert_eq!(
        input.permission_count(),
        if scenario == Scenario::RichTool { 2 } else { 0 }
    );
    guest
        .run_concurrent(async |a| lifecycle.call_shutdown(a).await)
        .await??
        .map_err(|error| anyhow::anyhow!("shutdown: {error:?}"))?;
    content::no_canary(&stdout.contents());
    content::no_canary(&stderr.contents());
    drop(guest);
    assert_eq!(
        Arc::strong_count(&provider),
        1,
        "core retained its provider after shutdown"
    );
    provider.assert_requests(scenario);
    Ok(())
}

fn acp_text(frames: &[Value], kind: &str) -> String {
    frames
        .iter()
        .map(|frame| &frame["params"]["update"])
        .filter(|update| update["sessionUpdate"] == kind)
        .filter_map(|update| update["content"]["text"].as_str())
        .collect()
}

struct Collect {
    events: Arc<Mutex<Vec<SessionEvent>>>,
    done: Option<tokio::sync::oneshot::Sender<()>>,
}

impl StreamConsumer<HostState> for Collect {
    type Item = SessionEvent;
    fn poll_consume(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        store: StoreContextMut<HostState>,
        mut source: Source<'_, SessionEvent>,
        _finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let mut buffer = Vec::with_capacity(32);
        source.read(store, &mut buffer)?;
        let mut events = self.events.lock().unwrap();
        if events.len() + buffer.len() > 256 {
            return Poll::Ready(Err(wasmtime::Error::msg("content event ceiling exceeded")));
        }
        events.extend(buffer);
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

impl Drop for Collect {
    fn drop(&mut self) {
        if let Some(done) = self.done.take() {
            let _ = done.send(());
        }
    }
}
