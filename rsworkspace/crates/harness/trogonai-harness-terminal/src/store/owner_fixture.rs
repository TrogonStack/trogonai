//! Durable-store fixtures shared by the owner reconciliation tests in
//! `store` and `native_session`.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::background_process::{BackgroundProcessError, BackgroundProcesses};
use trogonai_harness_host::memory::FixedEntropy;
use trogonai_harness_host::private_root::memory::MemoryPrivateRoots;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{LeafName, PrivateDirHandle};
use trogonai_harness_host::process_lineage::ProcessId;
use trogonai_harness_session::child_store::{ManagedChildKind, Mode, SessionChildCapability};
use trogonai_harness_types::process_token::ProcessInstanceToken;
use trogonai_harness_types::process_token::TokenMatch;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{Profile, SessionId};

use crate::attention::ActorRole;
use crate::authority::{
    AllowedControls, AuthorityClaim, AuthorityGeneration, AuthorityGrant, HolderProof, OwnerCatalogAuthorityClaim,
    OwnerCatalogPrincipal, OwnerCatalogProof, Principal,
};
use crate::request::StartPersistence;
use crate::shell::Backend;
use crate::text::AbsolutePath;
use crate::{AuthorityText, TerminalLifetime, TransportRole};

use super::authority_store::write_owner_catalog_authority;
use super::durable_session::{
    CatalogAlwaysAdmits, CloseCommitOutcome, CreateInput, DurableSession, ProfileCapacity, StoreError,
};
use super::observed_dir::{ObservedDir, Probe};
use super::options::Options;
use super::owner_identity::{OwnerIdentity, OwnerInstanceId};
use super::profile_store::{ProfileStore, catalog_authority_name};
use super::proof::owner_catalog_key;
use super::record::Record;
use super::record_store::{load_record, save_record};

pub(crate) use crate::store::constants::HOME;

pub(crate) fn id(text: &str) -> SessionId {
    SessionId::new(text).expect("a well-formed session id")
}

pub(crate) fn token_for(pid: u32) -> ProcessInstanceToken {
    format!("macos:{}:{pid}:0", "0".repeat(32))
        .parse()
        .expect("a well-formed process token")
}

/// The runtime process instance `instance_byte` running as `pid`.
pub(crate) fn instance_identity(instance_byte: u8, pid: u32) -> OwnerIdentity {
    OwnerIdentity::new(
        OwnerInstanceId::from_bytes([instance_byte; 16]),
        ProcessId::new(i32::try_from(pid).expect("a test pid fits")).expect("a test pid"),
        token_for(pid),
    )
}

/// The persisted form of [`instance_identity`].
pub(crate) fn instance_owner(instance_byte: u8, pid: u32) -> String {
    instance_identity(instance_byte, pid).to_string()
}

pub(crate) fn open_store(home: &Arc<MemoryPrivateDir>) -> ProfileStore {
    let roots = MemoryPrivateRoots::new().with_root(HOME, Arc::clone(home) as Arc<dyn PrivateDirHandle>);
    block_on(ProfileStore::open(&roots, Path::new(HOME), Options::default())).expect("a fresh home opens cleanly")
}

/// [`open_store`], with every directory the store opens reported to and
/// steered by `probe`.
pub(crate) fn open_observed_store(home: &Arc<MemoryPrivateDir>, probe: &Arc<Probe>) -> ProfileStore {
    let root = ObservedDir::root(Arc::clone(home) as Arc<dyn PrivateDirHandle>, HOME, Arc::clone(probe));
    let roots = MemoryPrivateRoots::new().with_root(HOME, root);
    block_on(ProfileStore::open(&roots, Path::new(HOME), Options::default())).expect("a fresh home opens cleanly")
}

pub(crate) fn owner_dir(home: &Arc<MemoryPrivateDir>, owner: &SessionId) -> Arc<dyn PrivateDirHandle> {
    let sessions_dir = home
        .dir(Profile::DIR_NAME)
        .and_then(|trogonai_dir| trogonai_dir.dir(Profile::SESSIONS_DIR))
        .expect("opening the store created its sessions directory");
    block_on(sessions_dir.open_or_create_child_dir(
        &LeafName::new(owner.as_str()).expect("a leaf name"),
        trogonai_harness_host::private_state::Mode::PRIVATE_DIR,
    ))
    .expect("an owner directory can be created")
    .into_handle()
}

pub(crate) fn owner_capability(dir: Arc<dyn PrivateDirHandle>, owner: &SessionId) -> SessionChildCapability {
    block_on(SessionChildCapability::init(dir, owner.as_str(), Mode::Writable))
        .expect("an owner directory that exists opens unrestricted")
}

pub(crate) struct AlwaysAdmits;

impl ProfileCapacity for AlwaysAdmits {
    fn ensure_profile_capacity<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _additional_bytes: u64,
    ) -> Pin<Box<dyn Future<Output = Result<(), StoreError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

pub(crate) fn principal(owner: &SessionId, backend: Backend) -> Principal {
    Principal {
        profile_user: AuthorityText::new("p").expect("well-formed text"),
        durable_session_id: owner.clone(),
        workspace_root: AuthorityText::new("/workspace").expect("well-formed text"),
        cwd: AuthorityText::new("/workspace").expect("well-formed text"),
        transport_role: TransportRole::Interactive,
        backend,
        lifetime: TerminalLifetime::Session,
    }
}

/// What [`DurableSession::create`] is asked to write for `terminal`.
pub(crate) fn create_input(
    owner: &SessionId,
    terminal: &SessionId,
    backend: Backend,
    host_identity: &str,
) -> CreateInput {
    CreateInput {
        session_id: terminal.clone(),
        host_identity: host_identity.to_owned(),
        shell: "/bin/sh".to_owned(),
        cwd: "/workspace".to_owned(),
        command: None,
        timeout_ms: None,
        backend,
        dimensions: crate::render::Dimensions::new(24, 80).expect("a well-formed size"),
        persistence: StartPersistence::new(
            AuthorityGrant::new(
                principal(owner, backend),
                ActorRole::Human,
                AllowedControls::full(),
                AuthorityGeneration::first(),
                Vec::new(),
            )
            .expect("a well-formed grant"),
            HolderProof::new([7u8; 32]).expect("a well-formed holder proof"),
        ),
        now_ms: 1_000,
    }
}

/// Writes one terminal for `owner` the way a host starting it would, owned
/// by `host_identity`, and returns the writer's own handle.
pub(crate) fn a_terminal(
    home: &Arc<MemoryPrivateDir>,
    owner: &SessionId,
    terminal: &SessionId,
    backend: Backend,
    host_identity: &str,
) -> DurableSession {
    block_on(DurableSession::create(
        owner_capability(owner_dir(home, owner), owner),
        create_input(owner, terminal, backend, host_identity),
        Options::default(),
        &FixedEntropy::repeating([0xab]),
        &AlwaysAdmits,
    ))
    .expect("a well-formed session starts")
}

/// [`a_terminal`], already running as `pid`.
pub(crate) fn a_running_terminal(
    home: &Arc<MemoryPrivateDir>,
    owner: &SessionId,
    terminal: &SessionId,
    host_identity: &str,
    pid: u32,
) -> DurableSession {
    let mut session = a_terminal(home, owner, terminal, Backend::Native, host_identity);
    block_on(session.mark_started(pid.to_string(), &token_for(pid), UnixMillis::new(1_001)))
        .expect("a starting session can be marked started");
    session
}

/// The claim [`create_input`]'s grant answers to.
pub(crate) fn holder_claim(owner: &SessionId, backend: Backend) -> AuthorityClaim {
    AuthorityClaim {
        principal: principal(owner, backend),
        actor: ActorRole::Human,
        generation: AuthorityGeneration::first(),
        proof: HolderProof::new([7u8; 32]).expect("a well-formed holder proof"),
        process_owner: None,
    }
}

/// [`a_terminal`] after its holder asked to close it, with the close
/// transaction written and authority revoked but the backend cleanup and
/// the final close still to do.
pub(crate) fn a_closing_terminal(mut session: DurableSession, owner: &SessionId) -> DurableSession {
    let backend = session.record().backend;
    let outcome = block_on(session.begin_close(
        &holder_claim(owner, backend),
        &CatalogAlwaysAdmits,
        &ScriptedProcesses::default(),
        UnixMillis::new(1_002),
    ));
    assert!(
        matches!(outcome, CloseCommitOutcome::Candidate(None)),
        "the holder's close is written: {outcome:?}"
    );
    session
}

/// Writes `owner`'s owner-catalog authority and returns the claim that
/// answers to it.
pub(crate) fn owner_catalog_claim(home: &Arc<MemoryPrivateDir>, owner: &SessionId) -> OwnerCatalogAuthorityClaim {
    let claim = OwnerCatalogAuthorityClaim {
        principal: OwnerCatalogPrincipal {
            profile_user: AuthorityText::new("p").expect("well-formed text"),
            durable_session_id: owner.clone(),
            workspace_root: AbsolutePath::new("/workspace").expect("an absolute path"),
            transport_role: TransportRole::Interactive,
        },
        actor: ActorRole::Human,
        proof: OwnerCatalogProof::new([9u8; 32]).expect("a well-formed proof"),
    };
    let name = catalog_authority_name(&owner_catalog_key(&claim.principal, claim.actor));
    let mut capability = owner_capability(owner_dir(home, owner), owner);
    block_on(write_owner_catalog_authority(&mut capability, &name, &claim))
        .expect("the owner-catalog authority writes down");
    claim
}

pub(crate) fn load(home: &Arc<MemoryPrivateDir>, owner: &SessionId, terminal: &SessionId) -> Record {
    let mut capability = owner_capability(owner_dir(home, owner), owner);
    block_on(load_record(&mut capability, terminal)).expect("the record reads back")
}

pub(crate) fn save(home: &Arc<MemoryPrivateDir>, owner: &SessionId, record: &Record) {
    let mut capability = owner_capability(owner_dir(home, owner), owner);
    block_on(save_record(&mut capability, record)).expect("the record writes down");
}

pub(crate) fn state_names(home: &Arc<MemoryPrivateDir>, owner: &SessionId) -> Vec<String> {
    let mut capability = owner_capability(owner_dir(home, owner), owner);
    let mut names: Vec<String> = block_on(capability.iterate(ManagedChildKind::TerminalState))
        .expect("the state branch lists")
        .iter()
        .map(|name| name.as_str().to_owned())
        .collect();
    names.sort();
    names
}

pub(crate) fn proof_names(home: &Arc<MemoryPrivateDir>, owner: &SessionId) -> Vec<String> {
    let mut capability = owner_capability(owner_dir(home, owner), owner);
    let mut names: Vec<String> = block_on(capability.iterate(ManagedChildKind::TerminalProofs))
        .expect("the proofs branch lists")
        .iter()
        .map(|name| name.as_str().to_owned())
        .collect();
    names.sort();
    names
}

/// Answers [`BackgroundProcesses::match_token`] per pid from a script, and
/// [`TokenMatch::Missing`] for any pid it was not told about.
#[derive(Default)]
pub(crate) struct ScriptedProcesses {
    answers: HashMap<String, TokenMatch>,
}

impl ScriptedProcesses {
    pub(crate) fn with(mut self, pid: u32, answer: TokenMatch) -> Self {
        self.answers.insert(pid.to_string(), answer);
        self
    }
}

impl BackgroundProcesses for ScriptedProcesses {
    fn match_token(&self, pid: &str, _expected: &ProcessInstanceToken) -> TokenMatch {
        self.answers.get(pid).copied().unwrap_or(TokenMatch::Missing)
    }

    fn signal_process(&self, _pid: &str, _expected: &ProcessInstanceToken) -> Result<(), BackgroundProcessError> {
        Err(BackgroundProcessError::ProcessNotFound)
    }
}
