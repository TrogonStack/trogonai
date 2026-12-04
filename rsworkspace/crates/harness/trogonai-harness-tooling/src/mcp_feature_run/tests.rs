use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedChild, ScriptedReply, ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, HttpTransport, NoEnvironment, SecretStore, Timer, Tracer};
use trogonai_harness_mcp::auth_effects::AuthEffectAccess;
use trogonai_harness_mcp::authorization::Authorizer;
use trogonai_harness_mcp::contract::McpTransport;
use trogonai_harness_mcp::credential_store::CredentialStore;
use trogonai_harness_mcp::elicitation::{Capabilities, LegacyUrlRetryDecision};
use trogonai_harness_mcp::features::{prompts, resources, tools};
use trogonai_harness_mcp::legacy_url_interaction::{FeatureInteraction, InteractionError, Requested};
use trogonai_harness_mcp::protocol_negotiation::Protocol as StdioProtocol;
use trogonai_harness_mcp::runtime::Access;
use trogonai_harness_mcp::server_runtime::catalog::{McpServerConfig, ServerState};
use trogonai_harness_mcp::server_runtime::connect::BareProtocolDiagnostic;
use trogonai_harness_mcp::server_runtime::connection::ConnectionControl;
use trogonai_harness_mcp::server_runtime::credential_lifecycle::CredentialLifecycle;
use trogonai_harness_mcp::server_runtime::published_tools::{NoReservedToolNames, ToolPublication};
use trogonai_harness_mcp::server_runtime::server::{McpServer, NoLegacyUrlWaiters};
use trogonai_harness_mcp::streamable_http::PostSeams;
use trogonai_harness_mcp::tool_subscription::ReaderFinish;

use super::*;

const ENDPOINT: &str = "https://example.test/mcp";

struct NeverFinished;

impl ReaderStatus for NeverFinished {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
    }
}

struct NobodyWaits;

#[async_trait::async_trait(?Send)]
impl LegacyUrlAsk for NobodyWaits {
    async fn ask(
        &mut self,
        _feature: &FeatureInteraction<'_>,
        _requested: &Requested,
    ) -> Result<LegacyUrlRetryDecision, InteractionError> {
        Ok(LegacyUrlRetryDecision::Declined)
    }
}

struct Harness {
    transport: Arc<ScriptedTransport>,
    timer: FixedTimer,
    home: Arc<MemoryPrivateDir>,
    cancel: CancelToken,
    waiters: NoLegacyUrlWaiters,
    reserved: NoReservedToolNames,
    attach: ScriptedChild,
    diagnostic: BareProtocolDiagnostic,
    tracer: Tracer,
    limits: tools::Limits,
    resources: resources::Limits,
    prompts: prompts::Limits,
    completion: completion::Limits,
}

impl Harness {
    fn silent() -> Self {
        Self {
            transport: Arc::new(ScriptedTransport::new().answering(ScriptedReply::new(200))),
            timer: FixedTimer::on(FixedClock::new()),
            home: MemoryPrivateDir::new(),
            cancel: CancelToken::default(),
            waiters: NoLegacyUrlWaiters,
            reserved: NoReservedToolNames,
            attach: ScriptedChild::new(),
            diagnostic: BareProtocolDiagnostic,
            tracer: Tracer::disabled(),
            limits: tools::Limits::default(),
            resources: resources::Limits::default(),
            prompts: prompts::Limits::default(),
            completion: completion::Limits::default(),
        }
    }

    fn publication(&self) -> ToolPublication<'_> {
        ToolPublication {
            server_name: "docs",
            server_instructions: None,
            transport: McpTransport::Http,
            protocol: StdioProtocol::Modern,
            reserved: &self.reserved,
            tracer: &self.tracer,
        }
    }

    fn connect<'call>(
        &'call self,
        publication: &'call ToolPublication<'call>,
        lifecycle: &'call CredentialLifecycle<'call>,
    ) -> ServerConnect<'call> {
        ServerConnect {
            publication,
            attach: &self.attach,
            seams: PostSeams {
                http: self.transport.as_ref(),
                clock: self.timer.clock(),
                timer: &self.timer,
            },
            control: ConnectionControl::default(),
            lifecycle,
            access: AuthEffectAccess {
                access: Access::Unrestricted,
                runtime_generation: 0,
                target: Target::FeatureServer("docs"),
            },
            waiters: &self.waiters,
            environment: &NoEnvironment,
            app_version: "1.2.3",
            limits: &self.limits,
            elicitation: Capabilities::default(),
            diagnostic: &self.diagnostic,
        }
    }

    fn run<'call>(
        &'call self,
        connect: ServerConnect<'call>,
        reader: &'call NeverFinished,
        discovering: bool,
    ) -> FeatureRun<'call, 'call> {
        FeatureRun {
            connect,
            reader,
            catalog_limits: FeatureLimits {
                resources: &self.resources,
                prompts: &self.prompts,
            },
            completion_limits: &self.completion,
            retiring: None,
            elicitation_host: None,
            runtime: RuntimeStatus {
                discovering,
                retiring: false,
                legacy_url_generation: 1,
            },
            catalog_invalidated: false,
        }
    }
}

fn authorizer(http: &Arc<ScriptedTransport>) -> Authorizer {
    let clock = FixedClock::new();
    Authorizer::new(
        Arc::clone(http) as Arc<dyn HttpTransport>,
        Arc::new(clock.clone()) as Arc<dyn Clock>,
        Arc::new(FixedTimer::on(clock)) as Arc<dyn Timer>,
        Arc::new(FixedEntropy::repeating([7])),
    )
}

fn credential_store(home: &Arc<MemoryPrivateDir>) -> CredentialStore {
    let clock = FixedClock::new();
    CredentialStore::new(
        PrivateStore::new(Arc::clone(home) as Arc<dyn PrivateDirHandle>),
        Arc::new(MemorySecretStore::new().disabled()) as Arc<dyn SecretStore>,
        Arc::new(clock.clone()) as Arc<dyn Clock>,
        Arc::new(FixedTimer::on(clock)) as Arc<dyn Timer>,
    )
}

fn lifecycle<'call>(
    authorizer: &'call Authorizer,
    store: &'call CredentialStore,
    harness: &'call Harness,
) -> CredentialLifecycle<'call> {
    CredentialLifecycle {
        authorizer,
        store,
        waiters: &harness.waiters,
        cancel: &harness.cancel,
        budget: Duration::from_secs(5),
    }
}

fn connected() -> WatchedServer<'static> {
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Http,
        url: Some(ENDPOINT.to_owned()),
        ..McpServerConfig::default()
    });
    server.state = ServerState::Ready;
    WatchedServer {
        server,
        subscription: None,
    }
}

#[test]
fn nothing_is_asked_of_a_server_while_the_servers_are_still_being_discovered() {
    let harness = Harness::silent();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let reader = NeverFinished;
    let mut watched = connected();

    let refusal = futures_executor::block_on(call_feature_for_model(
        &mut watched,
        &mut HashSet::new(),
        FeatureRequest::new(FeatureAction::PromptList, "docs"),
        FeatureCallOptions::new(64 * 1024),
        &mut NobodyWaits,
        harness.run(connect, &reader, true),
    ))
    .expect_err("discovery leaves nothing to ask");

    assert!(matches!(refusal, FeatureRunError::DiscoveryInProgress));
}

#[test]
fn a_server_that_publishes_no_prompts_has_no_prompt_catalog_to_show() {
    let harness = Harness::silent();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let reader = NeverFinished;
    let mut watched = connected();

    let result = futures_executor::block_on(call_feature_for_model(
        &mut watched,
        &mut HashSet::new(),
        FeatureRequest::new(FeatureAction::PromptList, "docs"),
        FeatureCallOptions::new(64 * 1024),
        &mut NobodyWaits,
        harness.run(connect, &reader, false),
    ))
    .expect("capability absence should guide the model to a supported action");
    let output: Value = serde_json::from_str(&result.model_output).unwrap();
    assert_eq!(output["unsupported"], true);
    assert_eq!(output["server"], "docs");
    assert_eq!(output["action"], "prompt_list");
    assert!(output["message"].as_str().unwrap().contains("prompts"));
    assert!(result.images.is_empty());
}

#[test]
fn a_server_that_publishes_no_resources_has_nothing_to_read() {
    let harness = Harness::silent();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let reader = NeverFinished;
    let mut watched = connected();
    let mut request = FeatureRequest::new(FeatureAction::ResourceRead, "docs");
    request.identity = "file:///readme.md";

    let result = futures_executor::block_on(call_feature_for_model(
        &mut watched,
        &mut HashSet::new(),
        request,
        FeatureCallOptions::new(64 * 1024),
        &mut NobodyWaits,
        harness.run(connect, &reader, false),
    ))
    .expect("capability absence should guide the model to a supported action");
    let output: Value = serde_json::from_str(&result.model_output).unwrap();
    assert_eq!(output["unsupported"], true);
    assert_eq!(output["action"], "resource_read");
    assert!(output["message"].as_str().unwrap().contains("resources"));
    assert!(result.images.is_empty());
}

#[test]
fn unsupported_actions_remain_subject_to_authority_and_output_limits() {
    for action in [
        FeatureAction::ResourceList,
        FeatureAction::ResourceTemplates,
        FeatureAction::ResourceRead,
        FeatureAction::PromptList,
        FeatureAction::PromptGet,
        FeatureAction::PromptComplete,
        FeatureAction::ResourceComplete,
    ] {
        for (access, limit) in [
            (Access::Unrestricted, 4096),
            (Access::Unrestricted, 1),
            (Access::Disabled, 4096),
        ] {
            let harness = Harness::silent();
            let authorizer = authorizer(&harness.transport);
            let store = credential_store(&harness.home);
            let lifecycle = lifecycle(&authorizer, &store, &harness);
            let publication = harness.publication();
            let connect = harness.connect(&publication, &lifecycle);
            let reader = NeverFinished;
            let mut watched = connected();
            let mut options = FeatureCallOptions::new(limit);
            options.access = access;
            let result = futures_executor::block_on(call_feature_for_model(
                &mut watched,
                &mut HashSet::new(),
                FeatureRequest::new(action, "docs"),
                options,
                &mut NobodyWaits,
                harness.run(connect, &reader, false),
            ));
            match access {
                Access::Disabled => assert!(matches!(result, Err(FeatureRunError::Access(_)))),
                _ if limit == 1 => {
                    assert!(matches!(result, Err(FeatureRunError::OutputLimitExceeded)))
                }
                _ => {
                    let result = result.expect("absent capability is model guidance");
                    let output: Value = serde_json::from_str(&result.model_output).unwrap();
                    assert_eq!(output["unsupported"], true);
                    assert_eq!(output["action"], action.label());
                    assert!(result.images.is_empty());
                }
            }
        }
    }
}

#[test]
fn supported_empty_catalog_is_distinct_from_an_unavailable_catalog() {
    for body in [
        br#"{"jsonrpc":"2.0","id":1,"result":{"prompts":[]}}"#.as_slice(),
        br#"{"jsonrpc":"2.0","id":1,"result":{"prompts":"invalid"}}"#.as_slice(),
    ] {
        let mut harness = Harness::silent();
        harness.transport = Arc::new(
            ScriptedTransport::new().answering(
                ScriptedReply::new(200)
                    .header("content-type", "application/json")
                    .body(body),
            ),
        );
        let authorizer = authorizer(&harness.transport);
        let store = credential_store(&harness.home);
        let lifecycle = lifecycle(&authorizer, &store, &harness);
        let publication = harness.publication();
        let connect = harness.connect(&publication, &lifecycle);
        let reader = NeverFinished;
        let mut watched = connected();
        watched.server.connection.capabilities.prompts = true;
        watched.server.connection.negotiated_protocol_version =
            trogonai_harness_mcp::protocol_negotiation::MODERN_PROTOCOL_VERSION.to_owned();
        let result = futures_executor::block_on(call_feature_for_model(
            &mut watched,
            &mut HashSet::new(),
            FeatureRequest::new(FeatureAction::PromptList, "docs"),
            FeatureCallOptions::new(4096),
            &mut NobodyWaits,
            harness.run(connect, &reader, false),
        ));
        if body.windows(7).any(|chunk| chunk == b"invalid") {
            assert!(matches!(result, Err(FeatureRunError::Query(_))));
        } else {
            let result = result.expect("a supported empty catalog is a successful listing");
            let output: Value = serde_json::from_str(&result.model_output).unwrap();
            assert!(output.get("unsupported").is_none());
            assert_eq!(output["items"], serde_json::json!([]));
        }
    }
}
