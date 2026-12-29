//! Host-adapter and real-component tests for the opt-in `skills-embed` world.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use trogonai_harness_contracts::provider::{
    EventStream, ProviderAdmission, ProviderError, ProviderRequest, StreamEvent,
};
use trogonai_harness_skills::{HostSkill, SkillCatalog, SkillLimits};
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::{FinishReason, ModelId, ProviderCompletion, ToolCall, ToolCallId, ToolName};
use trogonai_harness_wasmtime_host::skills_embed::exports::trogonstack::trogonai::agent::{
    Disposition, Observation, PermissionChoice, SessionEvent, TurnOutcome,
};
use trogonai_harness_wasmtime_host::skills_embed::trogonstack::trogonai::host_skills::{SkillError, SkillReadRequest};
use trogonai_harness_wasmtime_host::{
    Capability, ComponentProfile, HostProviderBackend, HostState, core_linker, embed_linker, engine,
    instantiate_skills_embed, skills_embed, skills_embed_linker, terminal_linker,
};
use wasmtime::StoreContextMut;
use wasmtime::component::{Component, Source, StreamConsumer, StreamResult};

fn sample_catalog() -> SkillCatalog {
    let review = HostSkill::new("review", "Review code changes carefully", "αβγ\nCheck invariants.")
        .expect("valid skill")
        .with_resource("notes/checklist.md", "1. Verify bounds.\n2. Confirm refusal paths.")
        .expect("valid resource");
    SkillCatalog::with_limits(
        [review],
        SkillLimits {
            max_chunk_bytes: 5,
            ..SkillLimits::default()
        },
    )
    .expect("valid catalog")
}

#[test]
fn default_denied_in_memory_and_unactivated_profiles_refuse_host_skills() {
    let mut skills_embed_denied = HostState::in_memory();
    skills_embed_denied.activate_skills_embed();

    for state in [
        HostState::denied(),
        HostState::in_memory(),
        // Even with a catalog attached, ordinary Core profile refuses skills until SkillsEmbed is activated.
        HostState::in_memory().with_skills(sample_catalog()),
        skills_embed_denied,
    ] {
        assert!(matches!(state.host_skills_catalog(), Err(SkillError::Denied)));
        assert!(matches!(
            state.host_skills_read(SkillReadRequest {
                name: Some("review".to_owned()),
                location: None,
                resource: None,
                offset: 0,
            }),
            Err(SkillError::Denied)
        ));
    }
}

#[test]
fn opt_in_host_skills_serves_catalog_multibyte_chunks_and_advances_epoch_on_revocation() {
    let mut state = HostState::in_memory().with_skills(sample_catalog());
    state.activate_skills_embed();
    assert_eq!(state.capability_catalog().profile(), ComponentProfile::SkillsEmbed);
    let initial_epoch = state.capability_catalog().epoch();

    let catalog = state.host_skills_catalog().expect("granted catalog");
    assert!(catalog.prompt_section.contains("<available_skills>"));
    assert!(catalog.prompt_section.contains("<name>review</name>"));
    assert!(
        catalog
            .prompt_section
            .contains("<location>host-skill:review</location>")
    );
    assert!(!catalog.prompt_section.contains("/Users/"));
    assert!(!catalog.prompt_section.contains("/home/"));

    // Multibyte chunking: "αβγ\n" is 7 bytes; max_chunk_bytes=5 fits "αβ" (4 bytes).
    let chunk1 = state
        .host_skills_read(SkillReadRequest {
            name: Some("review".to_owned()),
            location: Some("host-skill:review".to_owned()),
            resource: None,
            offset: 0,
        })
        .expect("first multibyte chunk");
    assert!(!chunk1.complete);
    assert!(chunk1.content.contains("αβ"));
    assert!(chunk1.content.contains("next_offset=\"4\""));
    assert!(chunk1.content.contains("<file>notes/checklist.md</file>"));

    let chunk2 = state
        .host_skills_read(SkillReadRequest {
            name: Some("review".to_owned()),
            location: Some("host-skill:review".to_owned()),
            resource: None,
            offset: 4,
        })
        .expect("second multibyte chunk");
    assert!(chunk2.content.contains("γ\n"));
    assert!(chunk2.content.contains("next_offset=\"7\""));

    // Refuses mid-character UTF-8 offset, path traversal, and missing/mismatched targets.
    assert!(matches!(
        state.host_skills_read(SkillReadRequest {
            name: Some("review".to_owned()),
            location: None,
            resource: None,
            offset: 1,
        }),
        Err(SkillError::InvalidRequest)
    ));
    assert!(matches!(
        state.host_skills_read(SkillReadRequest {
            name: Some("review".to_owned()),
            location: None,
            resource: Some("../etc/passwd".to_owned()),
            offset: 0,
        }),
        Err(SkillError::InvalidRequest)
    ));
    assert!(matches!(
        state.host_skills_read(SkillReadRequest {
            name: Some("missing".to_owned()),
            location: None,
            resource: None,
            offset: 0,
        }),
        Err(SkillError::NotFound)
    ));
    assert!(matches!(
        state.host_skills_read(SkillReadRequest {
            name: Some("review".to_owned()),
            location: Some("host-skill:other".to_owned()),
            resource: None,
            offset: 0,
        }),
        Err(SkillError::NotFound)
    ));

    // Budget smaller than a single multibyte scalar fails cleanly with LimitExceeded.
    let tiny = SkillCatalog::with_limits(
        [HostSkill::new("emoji", "Emoji skill", "🦀").expect("skill")],
        SkillLimits {
            max_chunk_bytes: 2,
            ..SkillLimits::default()
        },
    )
    .expect("tiny catalog");
    let mut tiny_state = HostState::in_memory().with_skills(tiny);
    tiny_state.activate_skills_embed();
    assert!(matches!(
        tiny_state.host_skills_read(SkillReadRequest {
            name: Some("emoji".to_owned()),
            location: None,
            resource: None,
            offset: 0,
        }),
        Err(SkillError::LimitExceeded)
    ));

    // Live availability toggle advances real AuthorityEpoch and blocks reads.
    let unavailable_epoch = state
        .set_capability_availability(Capability::SkillService, false)
        .expect("mark unavailable");
    assert!(unavailable_epoch > initial_epoch);
    assert_eq!(state.capability_catalog().epoch(), unavailable_epoch);
    assert!(matches!(
        state.host_skills_read(SkillReadRequest {
            name: Some("review".to_owned()),
            location: None,
            resource: None,
            offset: 0,
        }),
        Err(SkillError::Unavailable)
    ));

    let restored_epoch = state
        .set_capability_availability(Capability::SkillService, true)
        .expect("restore available");
    assert!(restored_epoch > unavailable_epoch);
    assert!(
        state
            .host_skills_read(SkillReadRequest {
                name: Some("review".to_owned()),
                location: None,
                resource: Some("notes/checklist.md".to_owned()),
                offset: 0,
            })
            .is_ok()
    );

    // Live revocation advances real AuthorityEpoch and denies all further calls.
    let revoked_epoch = state
        .revoke_capability(Capability::SkillService)
        .expect("revoke capability");
    assert!(revoked_epoch > restored_epoch);
    assert_eq!(state.capability_catalog().epoch(), revoked_epoch);
    assert!(!state.capability_catalog().granted(Capability::SkillService));
    assert!(!state.capability_catalog().available(Capability::SkillService));
    assert!(matches!(state.host_skills_catalog(), Err(SkillError::Denied)));
    assert!(matches!(
        state.host_skills_read(SkillReadRequest {
            name: Some("review".to_owned()),
            location: None,
            resource: None,
            offset: 0,
        }),
        Err(SkillError::Denied)
    ));
}

#[test]
fn skills_embed_linker_is_additive_and_preserves_existing_linkers() {
    let engine = engine().expect("engine");
    let _core = core_linker(&engine).expect("core linker");
    let _embed = embed_linker(&engine).expect("embed linker");
    let _terminal = terminal_linker(&engine).expect("terminal linker");
    let _skills = skills_embed_linker(&engine).expect("skills-embed linker");
}

fn skills_component() -> &'static (wasmtime::Engine, Component) {
    static COMPONENT: OnceLock<(wasmtime::Engine, Component)> = OnceLock::new();
    COMPONENT.get_or_init(|| {
        let path = support::required_component("trogonai-skills-embed.wasm");
        let engine = engine().expect("async component engine");
        let component = Component::from_file(&engine, path).expect("valid skills-embed component");
        (engine, component)
    })
}

fn system_prompt_text(request: &ProviderRequest) -> String {
    request
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::System { content } => Some(content.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn tool_result_texts(request: &ProviderRequest) -> Vec<String> {
    request
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .collect()
}

struct ScriptedProvider {
    turns: Arc<Mutex<Vec<Vec<ToolCall>>>>,
    sent: Arc<Mutex<Vec<ProviderRequest>>>,
    calls: Arc<AtomicUsize>,
    final_text: &'static str,
}

impl ScriptedProvider {
    fn new(tool_turns: Vec<Vec<ToolCall>>, final_text: &'static str) -> (Self, Arc<Mutex<Vec<ProviderRequest>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let provider = Self {
            turns: Arc::new(Mutex::new(tool_turns)),
            sent: Arc::clone(&sent),
            calls: Arc::new(AtomicUsize::new(0)),
            final_text,
        };
        (provider, sent)
    }
}

#[async_trait]
impl HostProviderBackend for ScriptedProvider {
    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(vec![ModelId::new("rust/test1").expect("model")])
    }

    async fn stream_admitted(
        &self,
        request: ProviderRequest,
        admission: &dyn ProviderAdmission,
    ) -> Result<EventStream, ProviderError> {
        admission
            .admit()
            .map_err(|error| ProviderError::Unauthorized(error.to_string()))?;
        if support::automatic_review::is_review(&request) {
            return Ok(support::automatic_review::cautious_verdict());
        }
        self.sent.lock().unwrap().push(request);
        let turn_index = self.calls.fetch_add(1, Ordering::SeqCst);
        let next_calls = {
            let turns = self.turns.lock().unwrap();
            turns.get(turn_index).cloned().unwrap_or_default()
        };
        if !next_calls.is_empty() {
            let mut events: Vec<Result<StreamEvent, ProviderError>> = next_calls
                .iter()
                .map(|call| {
                    Ok(StreamEvent::ToolCallStarted {
                        id: call.id.clone(),
                        name: call.name.clone(),
                    })
                })
                .collect();
            events.push(Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                tool_calls: next_calls,
                finish_reason: Some(FinishReason::ToolCalls),
                ..ProviderCompletion::default()
            }))));
            return Ok(Box::pin(futures_util::stream::iter(events)));
        }
        let text = self.final_text.to_owned();
        Ok(Box::pin(futures_util::stream::iter([
            Ok(StreamEvent::Content(text.clone())),
            Ok(StreamEvent::Finished(Box::new(ProviderCompletion {
                content: Some(text),
                finish_reason: Some(FinishReason::Stop),
                ..ProviderCompletion::default()
            }))),
        ])))
    }
}

struct Forward(tokio::sync::mpsc::UnboundedSender<SessionEvent>);

impl StreamConsumer<HostState> for Forward {
    type Item = SessionEvent;

    fn poll_consume(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        store: StoreContextMut<HostState>,
        mut source: Source<'_, SessionEvent>,
        _finish: bool,
    ) -> Poll<wasmtime::Result<StreamResult>> {
        let mut buffer = Vec::with_capacity(64);
        source.read(store, &mut buffer)?;
        for event in buffer {
            if self.0.send(event).is_err() {
                return Poll::Ready(Ok(StreamResult::Dropped));
            }
        }
        Poll::Ready(Ok(StreamResult::Completed))
    }
}

async fn run_prompt_to_completion(
    store: &mut wasmtime::Store<HostState>,
    instance: &skills_embed::SkillsEmbed,
    session: wasmtime::component::ResourceAny,
    request_id: &str,
    prompt_text: &str,
) -> anyhow::Result<()> {
    let agent = instance.trogonstack_trogonai_agent();
    let receipt = store
        .run_concurrent(async |accessor| {
            agent
                .session()
                .call_prompt(
                    accessor,
                    session,
                    request_id.to_owned(),
                    prompt_text.to_owned(),
                    Vec::new(),
                )
                .await
        })
        .await??;
    assert_eq!(receipt.disposition, Disposition::Pending);
    tokio::time::timeout(
        support::HANG_GUARD,
        store.run_concurrent(async |accessor| {
            loop {
                let status = agent
                    .session()
                    .call_command_status(accessor, session, request_id.to_owned())
                    .await?;
                if status.disposition == Disposition::Accepted {
                    anyhow::ensure!(status.message.is_none(), "turn failed: {:?}", status.message);
                    return Ok::<_, anyhow::Error>(());
                }
                anyhow::ensure!(status.disposition == Disposition::Pending, "turn ended: {status:?}");
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }),
    )
    .await???;
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-skills-embed.wasm")]
#[tokio::test]
async fn skills_embed_component_denies_skills_by_default() -> anyhow::Result<()> {
    let (engine, component) = skills_component();
    let forced_call = ToolCall::local(
        ToolCallId::new("call_denied_skill").expect("id"),
        ToolName::new("skill").expect("tool"),
        r#"{"name":"review"}"#.to_owned(),
    );
    let (provider, sent) = ScriptedProvider::new(vec![vec![forced_call]], "done without skills");
    let host = HostState::in_memory().with_provider_service(support::host_provider_service(Arc::new(provider)));
    let (mut store, instance) = instantiate_skills_embed(engine, component, host).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = store
        .run_concurrent(async |accessor| {
            agent
                .call_open(accessor, Some(br#"{"defaultModel":"rust/test1"}"#.to_vec()))
                .await
        })
        .await??
        .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;

    run_prompt_to_completion(&mut store, &instance, session, "turn-1", "hello").await?;

    let requests = sent.lock().unwrap();
    assert!(requests.len() >= 2, "expected initial turn and tool refusal turn");
    let first = &requests[0];
    assert!(
        !system_prompt_text(first).contains("<available_skills>"),
        "default-deny embed session must not advertise skills"
    );
    assert!(
        !first.tools.iter().any(|tool| tool.name.as_str() == "skill"),
        "default-deny embed session must not expose the skill tool"
    );
    assert_eq!(tool_result_texts(&requests[1]), ["Unsupported tool: skill"]);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-skills-embed.wasm")]
#[tokio::test]
async fn skills_embed_component_serves_opt_in_skills_multibyte_chunks_and_refuses_bad_requests() -> anyhow::Result<()> {
    let (engine, component) = skills_component();
    let calls = vec![
        vec![ToolCall::local(
            ToolCallId::new("call_chunk1").expect("id"),
            ToolName::new("skill").expect("tool"),
            r#"{"name":"review","location":"host-skill:review"}"#.to_owned(),
        )],
        vec![ToolCall::local(
            ToolCallId::new("call_chunk2").expect("id"),
            ToolName::new("skill").expect("tool"),
            r#"{"name":"review","location":"host-skill:review","offset":4}"#.to_owned(),
        )],
        vec![ToolCall::local(
            ToolCallId::new("call_resource").expect("id"),
            ToolName::new("skill").expect("tool"),
            r#"{"name":"review","resource":"notes/checklist.md"}"#.to_owned(),
        )],
        vec![
            ToolCall::local(
                ToolCallId::new("call_traversal").expect("id"),
                ToolName::new("skill").expect("tool"),
                r#"{"name":"review","resource":"../etc/passwd"}"#.to_owned(),
            ),
            ToolCall::local(
                ToolCallId::new("call_missing").expect("id"),
                ToolName::new("skill").expect("tool"),
                r#"{"name":"does-not-exist"}"#.to_owned(),
            ),
        ],
    ];
    let (provider, sent) = ScriptedProvider::new(calls, "review complete");
    let host = HostState::in_memory()
        .with_skills(sample_catalog())
        .with_provider_service(support::host_provider_service(Arc::new(provider)));
    let (mut store, instance) = instantiate_skills_embed(engine, component, host).await?;
    let agent = instance.trogonstack_trogonai_agent();
    let session = store
        .run_concurrent(async |accessor| {
            agent
                .call_open(
                    accessor,
                    Some(br#"{"defaultModel":"rust/test1","permissionMode":"auto"}"#.to_vec()),
                )
                .await
        })
        .await??
        .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;

    run_prompt_to_completion(&mut store, &instance, session, "turn-1", "run review").await?;

    let requests = sent.lock().unwrap();
    assert_eq!(requests.len(), 5, "expected 4 tool turns + final answer");
    let prompt = system_prompt_text(&requests[0]);
    assert!(prompt.contains("<available_skills>"));
    assert!(prompt.contains("<name>review</name>"));
    assert!(prompt.contains("<location>host-skill:review</location>"));
    assert!(requests[0].tools.iter().any(|tool| tool.name.as_str() == "skill"));

    let all_results = tool_result_texts(requests.last().unwrap());
    assert!(
        all_results
            .iter()
            .any(|text| text.contains("αβ") && text.contains("next_offset=\"4\""))
    );
    assert!(
        all_results
            .iter()
            .any(|text| text.contains("γ\n") && text.contains("next_offset=\"7\""))
    );
    assert!(
        all_results
            .iter()
            .any(|text| text.contains("1. Ve") && text.contains("resource=\"notes/checklist.md\""))
    );
    assert!(
        all_results
            .iter()
            .any(|text| text.contains("invalid host skill request"))
    );
    assert!(
        all_results
            .iter()
            .any(|text| text.contains("requested host skill or resource was not found"))
    );
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-skills-embed.wasm")]
#[tokio::test]
async fn skills_embed_component_enforces_permission_rules_and_live_revocation() -> anyhow::Result<()> {
    let (engine, component) = skills_component();

    // 1) Deny permission rule suppresses `<available_skills>` and refuses calls.
    {
        let forced = ToolCall::local(
            ToolCallId::new("call_rule_denied").expect("id"),
            ToolName::new("skill").expect("tool"),
            r#"{"name":"review"}"#.to_owned(),
        );
        let (provider, sent) = ScriptedProvider::new(vec![vec![forced]], "rule denied");
        let host = HostState::in_memory()
            .with_skills(sample_catalog())
            .with_provider_service(support::host_provider_service(Arc::new(provider)));
        let (mut store, instance) = instantiate_skills_embed(engine, component, host).await?;
        let agent = instance.trogonstack_trogonai_agent();
        let config = br#"{"defaultModel":"rust/test1","permissionMode":"ask","permissionRules":[{"permission":"skill","pattern":"*","action":"deny"}]}"#;
        let session = store
            .run_concurrent(async |accessor| agent.call_open(accessor, Some(config.to_vec())).await)
            .await??
            .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
        run_prompt_to_completion(&mut store, &instance, session, "deny-turn", "review").await?;
        let requests = sent.lock().unwrap();
        assert!(!system_prompt_text(&requests[0]).contains("<available_skills>"));
        let results = tool_result_texts(&requests[1]);
        assert!(
            results
                .iter()
                .any(|text| text.contains("denied") || text.contains("Denied")),
            "permission rule deny must refuse skill call: {results:?}"
        );
    }

    // 2) Ask permission rule prompts the caller and respects RejectOnce / AllowOnce.
    for (choice, expect_body) in [
        (PermissionChoice::RejectOnce, false),
        (PermissionChoice::AllowOnce, true),
    ] {
        let ask_call = ToolCall::local(
            ToolCallId::new("call_ask_skill").expect("id"),
            ToolName::new("skill").expect("tool"),
            r#"{"name":"review"}"#.to_owned(),
        );
        let (provider, sent) = ScriptedProvider::new(vec![vec![ask_call]], "ask complete");
        let host = HostState::in_memory()
            .with_skills(sample_catalog())
            .with_provider_service(support::host_provider_service(Arc::new(provider)));
        let (mut store, instance) = instantiate_skills_embed(engine, component, host).await?;
        let agent = instance.trogonstack_trogonai_agent();
        let config = br#"{"defaultModel":"rust/test1","permissionMode":"ask","permissionRules":[{"permission":"skill","pattern":"*","action":"ask"}]}"#;
        let session = store
            .run_concurrent(async |accessor| agent.call_open(accessor, Some(config.to_vec())).await)
            .await??
            .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;
        let receipt = store
            .run_concurrent(async |accessor| {
                agent
                    .session()
                    .call_prompt(
                        accessor,
                        session,
                        "ask-turn".to_owned(),
                        "review".to_owned(),
                        Vec::new(),
                    )
                    .await
            })
            .await??;
        assert_eq!(receipt.disposition, Disposition::Pending);
        let stream = store
            .run_concurrent(async |accessor| agent.session().call_events(accessor, session, None).await)
            .await??
            .map_err(|error| anyhow::anyhow!("events: {error:?}"))?;
        let (send, mut receive) = tokio::sync::mpsc::unbounded_channel();
        stream.pipe(&mut store, Forward(send))?;
        let mut asked = false;
        tokio::time::timeout(
            support::HANG_GUARD,
            store.run_concurrent(async |accessor| {
                while let Some(event) = receive.recv().await {
                    if let Observation::PermissionRequested(permission) = &event.event {
                        assert_eq!(permission.tool_name, "skill");
                        asked = true;
                        let reply = agent
                            .session()
                            .call_respond_permission(
                                accessor,
                                session,
                                "perm-reply".to_owned(),
                                permission.request_id,
                                choice,
                            )
                            .await?;
                        assert_eq!(reply.disposition, Disposition::Accepted);
                    }
                    if matches!(event.event, Observation::TurnFinished(TurnOutcome::Completed)) {
                        break;
                    }
                }
                Ok::<_, anyhow::Error>(())
            }),
        )
        .await???;
        assert!(asked, "ask mode must emit PermissionRequested for skill");
        let requests = sent.lock().unwrap();
        let results = tool_result_texts(&requests[1]);
        assert_eq!(
            results.iter().any(|text| text.contains("αβ")),
            expect_body,
            "choice {choice:?} result mismatch: {results:?}"
        );
    }

    // 3) Live mid-session revocation advances real epoch and denies subsequent reads.
    {
        let turn1_call = ToolCall::local(
            ToolCallId::new("call_before_revoke").expect("id"),
            ToolName::new("skill").expect("tool"),
            r#"{"name":"review"}"#.to_owned(),
        );
        let turn2_call = ToolCall::local(
            ToolCallId::new("call_after_revoke").expect("id"),
            ToolName::new("skill").expect("tool"),
            r#"{"name":"review","offset":4}"#.to_owned(),
        );
        let (provider, sent) = ScriptedProvider::new(vec![vec![turn1_call], vec![], vec![turn2_call]], "ok");
        let host = HostState::in_memory()
            .with_skills(sample_catalog())
            .with_provider_service(support::host_provider_service(Arc::new(provider)));
        let (mut store, instance) = instantiate_skills_embed(engine, component, host).await?;
        let agent = instance.trogonstack_trogonai_agent();
        let session = store
            .run_concurrent(async |accessor| {
                agent
                    .call_open(
                        accessor,
                        Some(br#"{"defaultModel":"rust/test1","permissionMode":"auto"}"#.to_vec()),
                    )
                    .await
            })
            .await??
            .map_err(|error| anyhow::anyhow!("open: {error:?}"))?;

        let epoch_before = store.data().capability_catalog().epoch();
        run_prompt_to_completion(&mut store, &instance, session, "turn-1", "read skill").await?;
        let epoch_after = store
            .data_mut()
            .revoke_capability(Capability::SkillService)
            .expect("revoke skill service mid-session");
        assert!(epoch_after > epoch_before, "revocation must advance authority epoch");
        run_prompt_to_completion(&mut store, &instance, session, "turn-2", "read next chunk").await?;

        let requests = sent.lock().unwrap();
        assert_eq!(requests.len(), 4);
        let turn1_results = tool_result_texts(&requests[1]);
        assert!(turn1_results.iter().any(|text| text.contains("αβ")));
        let turn2_results = tool_result_texts(&requests[3]);
        assert!(
            turn2_results
                .iter()
                .any(|text| text.contains("host skill capability was denied") || text.contains("denied")),
            "post-revocation skill read must fail closed: {turn2_results:?}"
        );
    }

    Ok(())
}
