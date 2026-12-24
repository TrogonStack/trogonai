use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedChild, ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, Command, HttpTransport, NoEnvironment, SecretStore, Timer, Tracer};

use super::*;
use crate::access_policy::Target;
use crate::auth_effects::AuthEffectAccess;
use crate::authorization::Authorizer;
use crate::contract::McpTransport;
use crate::credential_store::CredentialStore;
use crate::elicitation::Capabilities;
use crate::features::tools;
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::runtime::Access;
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::connect::BareProtocolDiagnostic;
use crate::server_runtime::connection::ConnectionControl;
use crate::server_runtime::credential_lifecycle::CredentialLifecycle;
use crate::server_runtime::published_tools::{NoReservedToolNames, ToolPublication};
use crate::server_runtime::server::NoLegacyUrlWaiters;
use crate::stdio_dispatcher::Dispatcher;
use crate::streamable_http::PostSeams;
use crate::tool_subscription::{ReaderFinish, Transport};

struct NeverFinished;

impl ReaderStatus for NeverFinished {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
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
}

impl Harness {
    fn new() -> Self {
        Self {
            transport: Arc::new(ScriptedTransport::new()),
            timer: FixedTimer::on(FixedClock::new()),
            home: MemoryPrivateDir::new(),
            cancel: CancelToken::default(),
            waiters: NoLegacyUrlWaiters,
            reserved: NoReservedToolNames,
            attach: ScriptedChild::new(),
            diagnostic: BareProtocolDiagnostic,
            tracer: Tracer::disabled(),
            limits: tools::Limits::default(),
        }
    }

    fn publication(&self) -> ToolPublication<'_> {
        ToolPublication {
            server_name: "docs",
            server_instructions: None,
            transport: McpTransport::Stdio,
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
                target: Target::ToolServer("docs"),
            },
            waiters: &self.waiters,
            environment: &NoEnvironment,
            app_version: "1.2.3",
            limits: &self.limits,
            elicitation: Capabilities::default(),
            diagnostic: &self.diagnostic,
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

fn child_server(child: &ScriptedChild) -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        ..McpServerConfig::default()
    });
    server.stdio_protocol = StdioProtocol::Modern;
    server.connection.tools_list_changed = true;
    let dispatcher =
        block_on(Dispatcher::start(child, Command::new("server"), 1, 64 * 1024)).expect("the child was attached");
    server.connection.transport = ServerTransport::Stdio(Box::new(dispatcher));
    server
}

fn finished(reason: FinishReason) -> SubscriptionState<'static> {
    let mut state = SubscriptionState::new(Transport::ModernStdio, 1, Vec::new());
    state.finish(reason);
    state
}

#[test]
fn a_subscription_still_running_is_not_taken() {
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    let mut held = Some(SubscriptionState::new(Transport::ModernStdio, 1, Vec::new()));

    let reason = take_finished_tool_subscription(&mut server, &mut held, RetainModernRefusal::Yes);

    assert!(reason.is_none());
    assert!(held.is_some());
}

#[test]
fn a_server_watching_nothing_has_no_subscription_to_take() {
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    let mut held: Option<SubscriptionState<'_>> = None;

    let reason = take_finished_tool_subscription(&mut server, &mut held, RetainModernRefusal::Yes);

    assert!(reason.is_none());
}

#[test]
fn a_finished_subscription_is_given_up_with_what_ended_it() {
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    server.connection.subscription.present = true;
    let mut held = Some(finished(FinishReason::Closed));

    let reason = take_finished_tool_subscription(&mut server, &mut held, RetainModernRefusal::Yes);

    assert_eq!(reason, Some(FinishReason::Closed));
    assert!(held.is_none());
    assert!(!server.connection.subscription.present);
}

#[test]
fn a_refusal_on_a_modern_connection_is_reported_without_being_given_up() {
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    let mut held = Some(finished(FinishReason::AuthenticationRequired));

    let reason = take_finished_tool_subscription(&mut server, &mut held, RetainModernRefusal::Yes);

    assert_eq!(reason, Some(FinishReason::AuthenticationRequired));
    assert!(held.is_some());
}

#[test]
fn a_refusal_a_caller_is_not_keeping_is_given_up_like_any_other() {
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    let mut held = Some(finished(FinishReason::AuthenticationRequired));

    let reason = take_finished_tool_subscription(&mut server, &mut held, RetainModernRefusal::No);

    assert_eq!(reason, Some(FinishReason::AuthenticationRequired));
    assert!(held.is_none());
}

#[test]
fn a_server_that_cannot_subscribe_is_left_unwatched() {
    let harness = Harness::new();
    let published = harness.publication();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    let mut held = Some(finished(FinishReason::Unsupported));
    let mut claimed = HashSet::new();

    block_on(recover_finished_tool_subscription(
        &mut server,
        &mut held,
        &mut claimed,
        harness.connect(&published, &lifecycle),
        &NeverFinished,
    ))
    .expect("there was nothing to recover");

    assert!(held.is_none());
}

#[test]
fn a_subscription_that_ended_for_any_other_reason_is_not_resumed() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    let mut held = Some(finished(FinishReason::Unsupported));
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);

    block_on(resume_tool_subscription_after_authentication(
        &mut server,
        &mut held,
        &mut HashSet::new(),
        connect,
        &NeverFinished,
    ))
    .expect("nothing was resumed");

    assert!(held.is_none());
}

#[test]
fn a_refusal_over_a_pipe_is_subscribed_to_again_once_it_is_settled() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    let mut held = Some(finished(FinishReason::AuthenticationRequired));
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);

    block_on(resume_tool_subscription_after_authentication(
        &mut server,
        &mut held,
        &mut HashSet::new(),
        connect,
        &NeverFinished,
    ))
    .expect("the subscription was opened again");

    assert!(held.is_some());
}

#[test]
fn a_closed_stream_over_a_pipe_is_subscribed_to_again() {
    let harness = Harness::new();
    let published = harness.publication();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    let mut held = Some(finished(FinishReason::Closed));
    let mut claimed = HashSet::new();

    block_on(recover_finished_tool_subscription(
        &mut server,
        &mut held,
        &mut claimed,
        harness.connect(&published, &lifecycle),
        &NeverFinished,
    ))
    .expect("the subscription was opened again");

    assert!(held.is_some());
    assert!(server.connection.subscription.present);
}
