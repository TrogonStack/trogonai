//! Startup and list-time owner recovery through the supported registry,
//! with close and recovery faults injected at the process and backend seams
//! over a real durable store.

use futures_executor::block_on;
use std::sync::Arc;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::process_lineage::NoProcessLineage;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::process_token::TokenMatch;
use trogonai_harness_types::time::UnixMillis;

use crate::lifecycle::Lifecycle;
use crate::result::StructuredErrorCode;
use crate::shell::Backend;
use crate::store::durable_session::DurableSession;
use crate::store::owner_fixture::{
    AlwaysAdmits, ScriptedProcesses, a_closing_terminal, a_running_terminal, a_terminal, id, instance_identity,
    instance_owner, load, open_store, owner_catalog_claim, save,
};
use crate::store::owner_identity::OwnerIdentity;
use crate::store::profile_store::ProfileStore;
use crate::tmux_session::{BackendSeams as TmuxBackendSeams, InvalidTmuxBackendIdentityError};

use super::{ActionFaultCode, ReconcileOwnerError, init, reconcile_owner};
use crate::native_session::registry::{
    FinalizeRecoveredCloseBackendError, FinalizeRecoveredNativeCloseError, RegistrySeams, SupportedRegistry, test_seams,
};

const NOW: UnixMillis = UnixMillis::new(5_000);
const GONE_HOST_PID: u32 = 301;
const LIVE_HOST_PID: u32 = 302;

fn this_host() -> OwnerIdentity {
    instance_identity(0xee, 900)
}

fn gone_host() -> String {
    instance_owner(0x01, GONE_HOST_PID)
}

fn live_host() -> String {
    instance_owner(0x02, LIVE_HOST_PID)
}

/// A registry for this host whose backend cleanup asks `processes` about
/// every terminal process, the way production's does.
fn registry_asking(processes: ScriptedProcesses) -> (SupportedRegistry<'static>, &'static ScriptedProcesses) {
    let processes: &'static ScriptedProcesses = Box::leak(Box::new(processes));
    let base = test_seams();
    let base_tmux: &'static TmuxBackendSeams<'static> = base.tmux;
    let tmux: &'static TmuxBackendSeams<'static> = Box::leak(Box::new(TmuxBackendSeams {
        background_processes: processes,
        ..*base_tmux
    }));
    let seams = RegistrySeams {
        tmux,
        host_identity: this_host(),
        ..base
    };
    (SupportedRegistry::for_seams(seams), processes)
}

fn start_up(profile: &mut ProfileStore, processes: ScriptedProcesses) -> SupportedRegistry<'static> {
    let (mut registry, processes) = registry_asking(processes);
    block_on(init(&mut registry, profile, &NoProcessLineage, processes, NOW))
        .expect("one owner's failure never stops the host from starting");
    registry
}

fn diagnostics_for(registry: &SupportedRegistry<'_>, terminal: &SessionId) -> Vec<String> {
    registry
        .recovery
        .diagnostics
        .iter()
        .filter(|diagnostic| &diagnostic.terminal_session_id == terminal)
        .map(|diagnostic| diagnostic.reason.clone())
        .collect()
}

fn close_pending(profile: &ProfileStore, owner: &SessionId, terminal: &SessionId) -> bool {
    let mut session = block_on(profile.open_existing(owner, terminal)).expect("the record opens");
    block_on(session.close_cleanup_pending()).expect("the close transaction reads")
}

fn still_writable(writer: &mut DurableSession, at: i64) {
    block_on(writer.append(b"still mine", UnixMillis::new(at), &AlwaysAdmits))
        .expect("the live sibling stays writable");
}

/// Owners every fixture below shares: one whose host is still running and
/// keeps writing, and one whose host is gone with a terminal that needs no
/// close.
struct Siblings {
    live_owner: SessionId,
    live: SessionId,
    live_writer: DurableSession,
    gone_owner: SessionId,
    gone: SessionId,
}

impl Siblings {
    fn write(home: &Arc<MemoryPrivateDir>) -> Self {
        let live_owner = id("owner-live");
        let live = id("terminal-live");
        let gone_owner = id("owner-gone");
        let gone = id("terminal-gone");
        let live_writer = a_running_terminal(home, &live_owner, &live, &live_host(), 402);
        drop(a_running_terminal(home, &gone_owner, &gone, &gone_host(), 403));
        Self {
            live_owner,
            live,
            live_writer,
            gone_owner,
            gone,
        }
    }

    fn live_processes(processes: ScriptedProcesses) -> ScriptedProcesses {
        processes
            .with(LIVE_HOST_PID, TokenMatch::Matched)
            .with(402, TokenMatch::Matched)
    }

    fn assert_settled(&mut self, home: &Arc<MemoryPrivateDir>, registry: &SupportedRegistry<'_>, at: i64) {
        assert!(diagnostics_for(registry, &self.live).is_empty());
        assert_eq!(load(home, &self.live_owner, &self.live).lifecycle, Lifecycle::Running);
        assert_eq!(load(home, &self.gone_owner, &self.gone).lifecycle, Lifecycle::Lost);
        still_writable(&mut self.live_writer, at);
    }
}

#[test]
fn startup_keeps_a_close_it_cannot_confirm_revokes_its_control_and_finishes_it_on_a_healthy_retry() {
    let home = MemoryPrivateDir::new();
    let mut profile = open_store(&home);
    let owner = id("owner-closing");
    let closing = id("terminal-closing");
    drop(a_closing_terminal(
        a_running_terminal(&home, &owner, &closing, &gone_host(), 401),
        &owner,
    ));
    let mut siblings = Siblings::write(&home);

    let unconfirmed = start_up(
        &mut profile,
        Siblings::live_processes(ScriptedProcesses::default().with(401, TokenMatch::Unavailable)),
    );

    assert_eq!(
        diagnostics_for(&unconfirmed, &closing),
        vec![
            "CloseTransactionReconciled".to_owned(),
            FinalizeRecoveredNativeCloseError::ProcessIdentityUnavailable.to_string(),
        ]
    );
    let kept = load(&home, &owner, &closing);
    assert_eq!(kept.lifecycle, Lifecycle::Closed);
    assert!(
        kept.authority_revoked,
        "stale control is revoked before cleanup is confirmed"
    );
    assert!(
        close_pending(&profile, &owner, &closing),
        "the close transaction stays as the retry intent"
    );
    siblings.assert_settled(&home, &unconfirmed, 5_001);

    let healthy = start_up(&mut profile, Siblings::live_processes(ScriptedProcesses::default()));

    assert_eq!(
        diagnostics_for(&healthy, &closing),
        vec!["CloseTransactionReconciled".to_owned()]
    );
    assert_eq!(load(&home, &owner, &closing).lifecycle, Lifecycle::Closed);
    assert!(!close_pending(&profile, &owner, &closing));
    siblings.assert_settled(&home, &healthy, 5_002);
}

#[test]
fn a_malformed_tmux_backend_identity_isolates_only_the_session_that_carries_it() {
    let home = MemoryPrivateDir::new();
    let mut profile = open_store(&home);
    let owner = id("owner-tmux");
    let tmux = id("terminal-tmux");
    drop(a_closing_terminal(
        a_terminal(&home, &owner, &tmux, Backend::Tmux, &gone_host()),
        &owner,
    ));
    let mut malformed = load(&home, &owner, &tmux);
    malformed.backend_identity = "../somebody-elses-namespace".to_owned();
    save(&home, &owner, &malformed);
    let mut siblings = Siblings::write(&home);

    let mut registry = start_up(&mut profile, Siblings::live_processes(ScriptedProcesses::default()));

    assert_eq!(
        diagnostics_for(&registry, &tmux),
        vec![
            "CloseTransactionReconciled".to_owned(),
            InvalidTmuxBackendIdentityError.to_string(),
        ]
    );
    assert!(block_on(registry.find(&tmux)).is_none());
    let kept = load(&home, &owner, &tmux);
    assert_eq!(kept.backend_identity, malformed.backend_identity);
    assert!(kept.authority_revoked);
    assert!(close_pending(&profile, &owner, &tmux));
    siblings.assert_settled(&home, &registry, 5_001);
}

#[test]
fn listing_propagates_the_exact_close_failure_of_its_own_owner_and_finishes_it_on_retry() {
    let home = MemoryPrivateDir::new();
    let profile = open_store(&home);
    let owner = id("owner-closing");
    let closing = id("terminal-closing");
    let other_owner = id("owner-other");
    let other = id("terminal-other");
    drop(a_closing_terminal(
        a_running_terminal(&home, &owner, &closing, &gone_host(), 401),
        &owner,
    ));
    drop(a_running_terminal(&home, &other_owner, &other, &gone_host(), 404));
    let claim = owner_catalog_claim(&home, &owner);
    let other_before = load(&home, &other_owner, &other);
    let clock = FixedClock::new();

    let (registry, processes) = registry_asking(ScriptedProcesses::default().with(401, TokenMatch::Unavailable));
    let error = block_on(reconcile_owner(&registry, &profile, &claim, processes, &clock))
        .expect_err("an unconfirmed close is not hidden from the caller");

    assert!(
        matches!(
            error,
            ReconcileOwnerError::CloseBackend(FinalizeRecoveredCloseBackendError::Native(
                FinalizeRecoveredNativeCloseError::ProcessIdentityUnavailable
            ))
        ),
        "{error:?}"
    );
    assert_eq!(error.action_fault_code(), StructuredErrorCode::InvalidLifecycle);
    assert!(close_pending(&profile, &owner, &closing));
    assert!(load(&home, &owner, &closing).authority_revoked);
    assert_eq!(other_before, load(&home, &other_owner, &other));

    let (registry, processes) = registry_asking(ScriptedProcesses::default());
    block_on(reconcile_owner(&registry, &profile, &claim, processes, &clock))
        .expect("a healthy retry finishes the close");

    assert_eq!(load(&home, &owner, &closing).lifecycle, Lifecycle::Closed);
    assert!(!close_pending(&profile, &owner, &closing));
    assert_eq!(other_before, load(&home, &other_owner, &other));
}
