//! Owner-scoped recovery over a real durable store: which records another
//! process may change, and which it must leave to the process that owns
//! them.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use futures_executor::{LocalPool, block_on};
use futures_util::task::LocalSpawnExt;
use trogonai_harness_host::memory::FixedEntropy;
use trogonai_harness_host::private_state::LeafName;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::process_token::TokenMatch;
use trogonai_harness_types::time::UnixMillis;

use crate::lifecycle::Lifecycle;
use crate::shell::Backend;

use super::durable_session::{DurableSession, StoreError};
use super::naming::record_name;
use super::observed_dir::{ObservedDir, Probe};
use super::options::Options;
use super::owner_fixture::{
    AlwaysAdmits, HOME, ScriptedProcesses, a_running_terminal, a_terminal, create_input, id, instance_identity,
    instance_owner, load, open_observed_store, open_store, owner_capability, owner_catalog_claim, owner_dir,
    proof_names, state_names,
};
use super::owner_identity::OwnerIdentity;
use super::profile_store::{ProfileStore, RecoveredList};

const THIS_HOST_PID: u32 = 900;

fn this_host() -> OwnerIdentity {
    instance_identity(0xee, THIS_HOST_PID)
}

fn recover(store: &mut ProfileStore, processes: &ScriptedProcesses) -> RecoveredList {
    block_on(store.recover(&this_host(), UnixMillis::new(5_000), processes)).expect("profile recovery finishes")
}

#[test]
fn a_start_paused_before_its_record_survives_concurrent_recovery_and_completes() {
    let home = MemoryPrivateDir::new();
    let mut recovering = open_store(&home);
    let owner = id("owner-1");
    let terminal = id("r-terminal");

    let probe = Arc::new(Probe::default());
    probe
        .gate
        .hold(LeafName::new(record_name(&terminal)).expect("a leaf name"));
    let observed = ObservedDir::root(owner_dir(&home, &owner), owner.as_str(), Arc::clone(&probe));
    let capability = owner_capability(observed, &owner);
    let input = create_input(&owner, &terminal, Backend::Native, &instance_owner(0x11, 101));

    let started: Rc<RefCell<Option<Result<DurableSession, StoreError>>>> = Rc::new(RefCell::new(None));
    let mut pool = LocalPool::new();
    let slot = Rc::clone(&started);
    pool.spawner()
        .spawn_local(async move {
            let entropy = FixedEntropy::repeating([0xab]);
            let outcome = DurableSession::create(capability, input, Options::default(), &entropy, &AlwaysAdmits).await;
            *slot.borrow_mut() = Some(outcome);
        })
        .expect("the start is spawned");
    pool.run_until_stalled();
    assert!(probe.gate.reached(), "the start is paused at its record write");
    let state_before = state_names(&home, &owner);
    let proofs_before = proof_names(&home, &owner);
    assert!(
        !state_before.iter().any(|name| name == &record_name(&terminal)),
        "no record exists yet: {state_before:?}"
    );

    let processes = ScriptedProcesses::default();
    let recovered = recover(&mut recovering, &processes);

    assert!(recovered.sessions.is_empty());
    assert!(
        recovered.diagnostics.is_empty(),
        "record absence alone is no orphan: {:?}",
        recovered.diagnostics
    );
    assert_eq!(state_before, state_names(&home, &owner));
    assert_eq!(proofs_before, proof_names(&home, &owner));

    probe.gate.release();
    pool.run();
    let mut session = started
        .borrow_mut()
        .take()
        .expect("the start ran to the end")
        .expect("the start completes");
    assert!(!block_on(session.reconcile_journals()).expect("the journal chain reads"));
    block_on(session.append(b"after recovery", UnixMillis::new(5_001), &AlwaysAdmits))
        .expect("the started terminal is writable");
    let reopened =
        block_on(recovering.open_existing(&owner, &terminal)).expect("the completed start opens like any other");
    assert_eq!(reopened.record().lifecycle, Lifecycle::Starting);
}

#[test]
fn recovering_a_gone_owner_leaves_live_and_unknown_owners_and_residents_unchanged() {
    let home = MemoryPrivateDir::new();
    let mut store = open_store(&home);
    let gone_owner = id("owner-gone");
    let live_owner = id("owner-live");
    let unknown_owner = id("owner-unknown");
    let resident_owner = id("owner-resident");
    let gone = id("terminal-gone");
    let live = id("terminal-live");
    let unknown = id("terminal-unknown");
    let resident = id("terminal-resident");

    drop(a_running_terminal(
        &home,
        &gone_owner,
        &gone,
        &instance_owner(0x01, 301),
        401,
    ));
    let mut live_writer = a_running_terminal(&home, &live_owner, &live, &instance_owner(0x02, 302), 402);
    drop(a_running_terminal(
        &home,
        &unknown_owner,
        &unknown,
        &instance_owner(0x03, 303),
        403,
    ));
    let resident_session = a_running_terminal(&home, &resident_owner, &resident, &instance_owner(0x04, 304), 404);
    store.register_resident(
        resident.clone(),
        Rc::new(futures_util::lock::Mutex::new(resident_session)),
    );

    let live_before = load(&home, &live_owner, &live);
    let unknown_before = load(&home, &unknown_owner, &unknown);
    let resident_before = load(&home, &resident_owner, &resident);
    let processes = ScriptedProcesses::default()
        .with(302, TokenMatch::Matched)
        .with(402, TokenMatch::Matched)
        .with(303, TokenMatch::Unavailable)
        .with(403, TokenMatch::Unavailable);

    let recovered = recover(&mut store, &processes);

    assert_eq!(load(&home, &gone_owner, &gone).lifecycle, Lifecycle::Lost);
    assert_eq!(live_before, load(&home, &live_owner, &live));
    assert_eq!(unknown_before, load(&home, &unknown_owner, &unknown));
    assert_eq!(resident_before, load(&home, &resident_owner, &resident));
    let touched: Vec<_> = recovered
        .sessions
        .iter()
        .map(|session| session.record().session_id.clone())
        .collect();
    assert_eq!(touched, vec![gone]);
    block_on(live_writer.append(b"still mine", UnixMillis::new(5_001), &AlwaysAdmits))
        .expect("the live owner keeps writing");
    assert_eq!(load(&home, &live_owner, &live).lifecycle, Lifecycle::Running);
}

#[test]
fn a_host_identity_naming_this_host_in_plain_text_grants_nothing() {
    let home = MemoryPrivateDir::new();
    let mut store = open_store(&home);
    let owner = id("owner-1");
    let terminal = id("r-terminal");
    drop(a_running_terminal(
        &home,
        &owner,
        &terminal,
        "trogonai-cli-terminal-host",
        501,
    ));
    let before = load(&home, &owner, &terminal);
    let processes = ScriptedProcesses::default().with(501, TokenMatch::Unavailable);

    let recovered =
        block_on(store.recover(&this_host(), UnixMillis::new(5_000), &processes)).expect("profile recovery finishes");

    assert!(recovered.sessions.is_empty());
    assert_eq!(before, load(&home, &owner, &terminal));
}

#[test]
fn reconciling_one_owner_leaves_its_held_terminals_and_every_other_owner_alone() {
    let home = MemoryPrivateDir::new();
    let store = open_store(&home);
    let owner = id("owner-1");
    let other_owner = id("owner-2");
    let held = id("terminal-held");
    let free = id("terminal-free");
    let other = id("terminal-other");
    let gone_host = instance_owner(0x01, 301);
    drop(a_running_terminal(&home, &owner, &held, &gone_host, 401));
    drop(a_running_terminal(&home, &owner, &free, &gone_host, 402));
    drop(a_running_terminal(&home, &other_owner, &other, &gone_host, 403));
    let claim = owner_catalog_claim(&home, &owner);
    let held_before = load(&home, &owner, &held);
    let other_before = load(&home, &other_owner, &other);

    let recovered = block_on(store.reconcile_owner(
        &claim,
        &this_host(),
        &|terminal| terminal == &held,
        UnixMillis::new(5_000),
        &ScriptedProcesses::default(),
    ))
    .expect("the owner reconciles");

    let touched: Vec<_> = recovered
        .sessions
        .iter()
        .map(|session| session.record().session_id.clone())
        .collect();
    assert_eq!(touched, vec![free.clone()]);
    assert_eq!(load(&home, &owner, &free).lifecycle, Lifecycle::Lost);
    assert_eq!(held_before, load(&home, &owner, &held));
    assert_eq!(other_before, load(&home, &other_owner, &other));
}

#[test]
fn a_store_fault_under_one_owner_is_that_owners_diagnostic_and_a_healthy_retry_finishes_it() {
    let home = MemoryPrivateDir::new();
    let probe = Arc::new(Probe::default());
    let mut store = open_observed_store(&home, &probe);
    let broken_owner = id("owner-broken");
    let healthy_owner = id("owner-healthy");
    let live_owner = id("owner-live");
    let broken = id("terminal-broken");
    let healthy = id("terminal-healthy");
    let live = id("terminal-live");
    let gone_host = instance_owner(0x01, 301);
    drop(a_running_terminal(&home, &broken_owner, &broken, &gone_host, 401));
    drop(a_running_terminal(&home, &healthy_owner, &healthy, &gone_host, 402));
    let mut live_writer = a_running_terminal(&home, &live_owner, &live, &instance_owner(0x02, 302), 403);
    let processes = ScriptedProcesses::default().with(302, TokenMatch::Matched);
    let broken_before = load(&home, &broken_owner, &broken);

    probe.fail_renames_under(&format!("{HOME}/.trogonai-agent/sessions/{broken_owner}"));
    let faulted = recover(&mut store, &processes);

    assert!(
        faulted
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.terminal_session_id == broken),
        "the fault is reported against the terminal it hit: {:?}",
        faulted.diagnostics
    );
    assert!(
        faulted
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.owner_session_id == broken_owner),
        "no other owner is blamed: {:?}",
        faulted.diagnostics
    );
    assert_eq!(broken_before.lifecycle, load(&home, &broken_owner, &broken).lifecycle);
    assert_eq!(load(&home, &healthy_owner, &healthy).lifecycle, Lifecycle::Lost);
    block_on(live_writer.append(b"through the fault", UnixMillis::new(5_001), &AlwaysAdmits))
        .expect("the live sibling stays writable while another owner fails");

    probe.heal();
    let retried = recover(&mut store, &processes);

    assert!(
        retried
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.terminal_session_id != broken),
        "the retry finishes cleanly: {:?}",
        retried.diagnostics
    );
    assert_eq!(load(&home, &broken_owner, &broken).lifecycle, Lifecycle::Lost);
    block_on(live_writer.append(b"after the retry", UnixMillis::new(5_002), &AlwaysAdmits))
        .expect("the live sibling stays writable after the retry");
    assert_eq!(load(&home, &live_owner, &live).lifecycle, Lifecycle::Running);
}

#[test]
fn listing_never_ends_a_tmux_session_that_only_startup_recovery_may_adopt() {
    let home = MemoryPrivateDir::new();
    let store = open_store(&home);
    let owner = id("owner-1");
    let tmux = id("terminal-tmux");
    drop(a_terminal(
        &home,
        &owner,
        &tmux,
        Backend::Tmux,
        &instance_owner(0x01, 301),
    ));
    let claim = owner_catalog_claim(&home, &owner);
    let before = load(&home, &owner, &tmux);

    let recovered = block_on(store.reconcile_owner(
        &claim,
        &this_host(),
        &|_| false,
        UnixMillis::new(5_000),
        &ScriptedProcesses::default(),
    ))
    .expect("the owner reconciles");

    assert!(recovered.sessions.is_empty());
    assert!(recovered.diagnostics.is_empty());
    assert_eq!(before, load(&home, &owner, &tmux));
}

const LARGE_CATALOG_OWNERS: usize = 200;

#[test]
fn owner_scoped_reconciliation_opens_only_its_owner_on_a_large_catalog() {
    let home = MemoryPrivateDir::new();
    let probe = Arc::new(Probe::default());
    let mut store = open_observed_store(&home, &probe);
    let live_host = instance_owner(0x02, 302);
    let owners: Vec<_> = (0..LARGE_CATALOG_OWNERS)
        .map(|index| id(&format!("owner-{index:04}")))
        .collect();
    for (index, owner) in owners.iter().enumerate() {
        drop(a_running_terminal(
            &home,
            owner,
            &id(&format!("terminal-{index:04}")),
            &live_host,
            1_000 + u32::try_from(index).expect("a small index"),
        ));
    }
    let claimed = &owners[LARGE_CATALOG_OWNERS / 2];
    let claim = owner_catalog_claim(&home, claimed);
    let processes = ScriptedProcesses::default().with(302, TokenMatch::Matched);
    let sessions_prefix = format!("{HOME}/.trogonai-agent/sessions/");
    let owners_opened = |opened: Vec<String>| -> std::collections::BTreeSet<String> {
        opened
            .iter()
            .filter_map(|path| path.strip_prefix(&sessions_prefix))
            .filter_map(|rest| rest.split('/').next())
            .map(str::to_owned)
            .collect()
    };

    probe.forget_opened();
    let profile_started = std::time::Instant::now();
    let profile_wide = recover(&mut store, &processes);
    let profile_elapsed = profile_started.elapsed();
    let profile_owners = owners_opened(probe.opened());

    probe.forget_opened();
    let owner_started = std::time::Instant::now();
    let owner_scoped =
        block_on(store.reconcile_owner(&claim, &this_host(), &|_| false, UnixMillis::new(5_000), &processes))
            .expect("the claimed owner reconciles");
    let owner_elapsed = owner_started.elapsed();
    let owner_owners = owners_opened(probe.opened());

    eprintln!(
        "large catalog of {LARGE_CATALOG_OWNERS} owners: profile-wide recovery opened \
         {} owners in {profile_elapsed:?}; owner-scoped reconciliation opened {} in \
         {owner_elapsed:?}",
        profile_owners.len(),
        owner_owners.len(),
    );
    assert!(profile_wide.sessions.is_empty() && owner_scoped.sessions.is_empty());
    assert_eq!(profile_owners.len(), LARGE_CATALOG_OWNERS);
    assert_eq!(owner_owners.into_iter().collect::<Vec<_>>(), vec![claimed.to_string()]);
}
