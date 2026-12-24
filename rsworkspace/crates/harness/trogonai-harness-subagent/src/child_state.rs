//! The parent's registry of managed children and their active work.

use std::fmt::Write as _;
use std::time::Duration;

use trogonai_harness_host::private_state::PrivateFileLock;
use trogonai_harness_host::{CancelToken, Clock, HostFailureError, Timer};
use trogonai_harness_session::child_store::{ChildStoreError, ManagedChildKind, ManagedName, SessionChildCapability};

use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_text::is_terminal_safe;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::recovery::ModelFailureDiagnostic;

use crate::limits::MAX_ADMISSION_ITEMS;
use crate::validation::{valid_agent_name, valid_instructions, validate_id};

mod constants;

use constants::{LOCK_DEADLINE, LOCK_FILE, STATE_FILE};
pub use constants::{MAX_CHILDREN, MAX_STATE_BYTES, SCHEMA_VERSION};

/// What a persistent child is called and how it is instructed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistentIdentity {
    /// The agent name this child answers to.
    pub agent: String,
    /// Standing instructions for the child.
    pub instructions: String,
}

/// Whether a managed child is one-off or persistent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// One prompt, then done.
    OneOff,
    /// Stays available for more work.
    Persistent(PersistentIdentity),
}

impl Kind {
    /// The spelling this kind is written under.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::OneOff => "one_off",
            Self::Persistent(_) => "persistent",
        }
    }
}

/// Where a managed child is in its lifecycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Phase {
    /// Alive with nothing underway.
    Idle,
    /// Working.
    Running,
    /// Stopped on a permission nobody has answered.
    AwaitingApproval,
    /// Stopped part way through.
    Interrupted,
    /// Nothing more will happen without a new request.
    Finished,
}

impl Phase {
    /// The spelling this phase is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Running => "running",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Interrupted => "interrupted",
            Self::Finished => "finished",
        }
    }
}

/// How one unit of managed work ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WorkOutcome {
    /// The child finished what it was asked to do.
    Completed,
    /// The child stopped because something went wrong.
    Failed,
    /// Somebody cancelled the child.
    Cancelled,
    /// The child stopped part way through.
    Interrupted,
}

impl WorkOutcome {
    /// The spelling this outcome is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }
}

/// Work a managed child is doing right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveWork {
    /// The operation identity for this work.
    pub id: String,
    /// What was asked, hashed for replay checks.
    pub request_fingerprint: ContentHash,
    /// The prompt or message being executed.
    pub message: String,
    /// What the root user was working towards.
    pub root_user_intent_context: String,
    /// What the root user actually said.
    pub root_user_messages: Vec<String>,
    /// Whether the root-user evidence is complete.
    pub root_user_evidence_complete: bool,
    /// How permissions are applied for this work.
    pub permission_mode: PermissionMode,
    /// When the work was queued.
    pub created_at_ms: i64,
}

impl ActiveWork {
    /// Builds the queued message a managed owner turn consumes.
    #[must_use]
    pub fn queued_message(&self, parent_id: &SessionId, instructions: &str) -> DelegatedQueuedMessage {
        DelegatedQueuedMessage {
            id: self.id.clone(),
            source_id: parent_id.as_str().to_owned(),
            content: self.message.clone(),
            system_prompt_overlay: instructions.to_owned(),
            root_user_intent_context: self.root_user_intent_context.clone(),
            root_user_messages: self.root_user_messages.clone(),
            root_user_evidence_complete: self.root_user_evidence_complete,
            created_at_ms: self.created_at_ms,
        }
    }
}

/// One queued turn as the managed owner path constructs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DelegatedQueuedMessage {
    /// The operation identity for this work.
    pub id: String,
    /// Which session asked for it.
    pub source_id: String,
    /// What was said.
    pub content: String,
    /// Instructions layered onto the system prompt.
    pub system_prompt_overlay: String,
    /// What the root user was working towards.
    pub root_user_intent_context: String,
    /// What the root user actually said.
    pub root_user_messages: Vec<String>,
    /// Whether the root-user evidence is complete.
    pub root_user_evidence_complete: bool,
    /// When the work was queued.
    pub created_at_ms: i64,
}

/// One managed child in a parent's registry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Child {
    /// The child's session id.
    pub id: SessionId,
    /// Whether it is one-off or persistent.
    pub kind: Kind,
    /// Where it is in its lifecycle.
    pub phase: Phase,
    /// How many units of work have started.
    pub work_generation: u64,
    /// Work underway right now, when there is any.
    pub active: Option<ActiveWork>,
    /// The last work id that finished or stopped.
    pub last_work_id: Option<String>,
    /// The fingerprint of the last finished request.
    pub last_request_fingerprint: Option<ContentHash>,
    /// How the last work ended.
    pub last_outcome: Option<WorkOutcome>,
    /// Why the last work failed, when it did.
    pub last_failure: Option<ModelFailureDiagnostic>,
}

impl Child {
    /// The persistent agent name, when this child has one.
    #[must_use]
    pub fn agent_name(&self) -> Option<&str> {
        match &self.kind {
            Kind::OneOff => None,
            Kind::Persistent(identity) => Some(identity.agent.as_str()),
        }
    }

    /// The standing instructions, when this child has any.
    #[must_use]
    pub fn instructions(&self) -> &str {
        match &self.kind {
            Kind::OneOff => "",
            Kind::Persistent(identity) => identity.instructions.as_str(),
        }
    }
}

/// The parent's view of every managed child it owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registry {
    /// Which parent owns this registry.
    pub parent_id: SessionId,
    /// Bumps whenever a child changes.
    pub generation: u64,
    /// Every child this parent currently knows about.
    pub children: Vec<Child>,
}

impl Registry {
    /// Starts an empty registry for one parent.
    ///
    /// # Errors
    ///
    /// [`RegistryError::InvalidParentId`] when the parent id is not valid.
    pub fn new(parent_id: impl AsRef<str>) -> Result<Self, RegistryError> {
        Ok(Self {
            parent_id: validate_id(parent_id.as_ref())?,
            generation: 0,
            children: Vec::new(),
        })
    }

    /// Finds one child by session id.
    #[must_use]
    pub fn find_by_id(&mut self, child_id: &str) -> Option<&mut Child> {
        self.children.iter_mut().find(|child| child.id.as_str() == child_id)
    }

    /// Finds one persistent child by agent name.
    #[must_use]
    pub fn find_persistent(&mut self, agent: &str) -> Option<&mut Child> {
        self.children
            .iter_mut()
            .find(|child| child.agent_name().is_some_and(|name| name == agent))
    }

    /// Finds the child carrying one operation id in active or last work.
    #[must_use]
    pub fn find_by_operation(&self, operation_id: &str) -> Option<&Child> {
        self.children.iter().find(|child| {
            child.active.as_ref().is_some_and(|active| active.id == operation_id)
                || child
                    .last_work_id
                    .as_deref()
                    .is_some_and(|work_id| work_id == operation_id)
        })
    }

    /// Reads the request fingerprint tied to one operation id.
    #[must_use]
    pub fn operation_fingerprint(child: &Child, operation_id: &str) -> Option<ContentHash> {
        if let Some(active) = child.active.as_ref()
            && active.id == operation_id
        {
            return Some(active.request_fingerprint);
        }
        if child.last_work_id.as_deref() == Some(operation_id) {
            return child.last_request_fingerprint;
        }
        None
    }

    /// Appends a new one-off child that is already running, and answers its id.
    ///
    /// # Errors
    ///
    /// [`RegistryError`] when the registry cannot accept the child.
    pub fn append_one_off(&mut self, child_id: &str, active: ActiveWork) -> Result<SessionId, RegistryError> {
        self.append_child(Child {
            id: validate_id(child_id)?,
            kind: Kind::OneOff,
            phase: Phase::Running,
            work_generation: 1,
            active: Some(active),
            last_work_id: None,
            last_request_fingerprint: None,
            last_outcome: None,
            last_failure: None,
        })
    }

    /// Appends a new persistent child that is already running, and answers its id.
    ///
    /// # Errors
    ///
    /// [`RegistryError`] when the registry cannot accept the child.
    pub fn append_persistent(
        &mut self,
        child_id: &str,
        agent: &str,
        instructions: &str,
        active: ActiveWork,
    ) -> Result<SessionId, RegistryError> {
        if !valid_agent_name(agent) || !valid_instructions(instructions) {
            return Err(RegistryError::InvalidState);
        }
        if self.find_persistent(agent).is_some() {
            return Err(RegistryError::AgentAlreadyExists);
        }
        self.append_child(Child {
            id: validate_id(child_id)?,
            kind: Kind::Persistent(PersistentIdentity {
                agent: agent.to_owned(),
                instructions: instructions.to_owned(),
            }),
            phase: Phase::Running,
            work_generation: 1,
            active: Some(active),
            last_work_id: None,
            last_request_fingerprint: None,
            last_outcome: None,
            last_failure: None,
        })
    }

    fn append_child(&mut self, child: Child) -> Result<SessionId, RegistryError> {
        if self.children.len() >= MAX_CHILDREN {
            return Err(RegistryError::CapacityExceeded);
        }
        if self.find_by_id(child.id.as_str()).is_some() {
            return Err(RegistryError::ChildAlreadyExists);
        }
        let id = child.id.clone();
        self.children.push(child);
        self.generation = self.generation.saturating_add(1);
        Ok(id)
    }

    /// Starts more work on an existing persistent child.
    ///
    /// # Errors
    ///
    /// [`RegistryError`] when the child cannot accept the work.
    pub fn start_persistent_work(
        &mut self,
        agent: &str,
        instructions: Option<&str>,
        active: ActiveWork,
    ) -> Result<&mut Child, RegistryError> {
        if let Some(value) = instructions
            && (value.is_empty() || !valid_instructions(value))
        {
            return Err(RegistryError::InvalidState);
        }
        let index = self
            .children
            .iter()
            .position(|child| child.agent_name().is_some_and(|name| name == agent))
            .ok_or(RegistryError::ChildNotFound)?;
        match self.children[index].phase {
            Phase::Idle | Phase::Interrupted => {}
            Phase::Running | Phase::AwaitingApproval => return Err(RegistryError::ChildBusy),
            Phase::Finished => return Err(RegistryError::ChildNotFound),
        }
        if let Some(value) = instructions {
            match &mut self.children[index].kind {
                Kind::OneOff => return Err(RegistryError::ChildNotFound),
                Kind::Persistent(identity) => identity.instructions = value.to_owned(),
            }
        }
        self.children[index].active = Some(active);
        self.children[index].phase = Phase::Running;
        self.children[index].work_generation = self.children[index].work_generation.saturating_add(1);
        self.generation = self.generation.saturating_add(1);
        Ok(&mut self.children[index])
    }

    /// Records one unit of work as finished.
    ///
    /// # Errors
    ///
    /// [`RegistryError`] when the work id does not match what is active.
    pub fn finish(
        &mut self,
        child_id: &str,
        work_id: &str,
        outcome: WorkOutcome,
        failure: Option<ModelFailureDiagnostic>,
    ) -> Result<(), RegistryError> {
        let child = self.find_by_id(child_id).ok_or(RegistryError::ChildNotFound)?;
        let active = child.active.as_ref().ok_or(RegistryError::StaleWork)?;
        if active.id != work_id {
            return Err(RegistryError::StaleWork);
        }
        if failure.is_some() && outcome != WorkOutcome::Failed {
            return Err(RegistryError::InvalidState);
        }
        child.last_work_id = Some(work_id.to_owned());
        child.last_request_fingerprint = Some(active.request_fingerprint);
        child.last_outcome = Some(outcome);
        child.last_failure = failure;
        child.active = None;
        child.phase = match child.kind {
            Kind::OneOff => Phase::Finished,
            Kind::Persistent(_) => Phase::Idle,
        };
        self.generation = self.generation.saturating_add(1);
        Ok(())
    }

    /// Marks every running child interrupted and clears active ownership.
    pub fn interrupt_active(&mut self) {
        let mut changed = false;
        for child in &mut self.children {
            if child.phase != Phase::Running && child.phase != Phase::AwaitingApproval {
                continue;
            }
            if let Some(active) = child.active.take() {
                child.last_work_id = Some(active.id);
                child.last_request_fingerprint = Some(active.request_fingerprint);
                child.last_outcome = Some(WorkOutcome::Interrupted);
                child.last_failure = None;
            }
            child.phase = Phase::Interrupted;
            changed = true;
        }
        if changed {
            self.generation = self.generation.saturating_add(1);
        }
    }
}

/// Why a registry mutation failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum RegistryError {
    /// The parent id could not name a session.
    #[error("invalid parent id")]
    InvalidParentId,
    /// The registry or one child was in an impossible state.
    #[error("invalid state")]
    InvalidState,
    /// No child matched the request.
    #[error("child not found")]
    ChildNotFound,
    /// The child already has active work.
    #[error("child busy")]
    ChildBusy,
    /// A persistent agent name is already taken.
    #[error("agent already exists")]
    AgentAlreadyExists,
    /// That child id is already present.
    #[error("child already exists")]
    ChildAlreadyExists,
    /// The registry is full.
    #[error("capacity exceeded")]
    CapacityExceeded,
    /// The work id no longer matches what is active.
    #[error("stale work")]
    StaleWork,
}

impl From<crate::validation::ValidationError> for RegistryError {
    fn from(_: crate::validation::ValidationError) -> Self {
        Self::InvalidParentId
    }
}

/// Why a persisted registry could not be read back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum RegistryCodecError {
    /// The JSON did not match the contract.
    #[error("invalid state")]
    InvalidState,
    /// The parent id in the file did not match the caller.
    #[error("invalid parent id")]
    InvalidParentId,
    /// The schema version is not supported.
    #[error("unsupported schema")]
    UnsupportedSchema,
}

/// Encodes one registry as JSON.
///
/// # Errors
///
/// [`RegistryCodecError::InvalidState`] when rendering fails.
pub fn render_registry(registry: &Registry) -> Result<String, RegistryCodecError> {
    let mut out = String::new();
    write!(out, "{{\"schema_version\":{},\"parent_id\":", SCHEMA_VERSION)
        .map_err(|_| RegistryCodecError::InvalidState)?;
    write_json_string(&mut out, registry.parent_id.as_str());
    write!(out, ",\"generation\":{},\"children\":[", registry.generation)
        .map_err(|_| RegistryCodecError::InvalidState)?;
    for (index, child) in registry.children.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        render_child(&mut out, child)?;
    }
    out.push_str("]}");
    Ok(out)
}

/// Parses one registry from JSON.
///
/// # Errors
///
/// [`RegistryCodecError`] when the bytes do not describe a valid registry.
pub fn parse_registry(bytes: &str, parent_id: &str) -> Result<Registry, RegistryCodecError> {
    let value: serde_json::Value = serde_json::from_str(bytes).map_err(|_| RegistryCodecError::InvalidState)?;
    let root = object(&value)?;
    exact_fields(root, &["schema_version", "parent_id", "generation", "children"])?;
    let version = unsigned(root, "schema_version")?;
    if version != 1 && version != SCHEMA_VERSION {
        return Err(RegistryCodecError::UnsupportedSchema);
    }
    let stored_parent = string(root, "parent_id")?;
    if stored_parent != parent_id {
        return Err(RegistryCodecError::InvalidParentId);
    }
    let children_value = root.get("children").ok_or(RegistryCodecError::InvalidState)?;
    let Some(children_array) = children_value.as_array() else {
        return Err(RegistryCodecError::InvalidState);
    };
    if children_array.len() > MAX_CHILDREN {
        return Err(RegistryCodecError::InvalidState);
    }
    let mut registry = Registry::new(parent_id).map_err(|_| RegistryCodecError::InvalidParentId)?;
    registry.generation = unsigned(root, "generation")?;
    registry.children = children_array
        .iter()
        .map(|child| parse_child(child, version))
        .collect::<Result<_, _>>()?;
    validate_registry(&registry)?;
    Ok(registry)
}

fn render_child(out: &mut String, child: &Child) -> Result<(), RegistryCodecError> {
    out.push_str("{\"id\":");
    write_json_string(out, child.id.as_str());
    out.push_str(",\"kind\":");
    write_json_string(out, child.kind.label());
    out.push_str(",\"persistent\":");
    match &child.kind {
        Kind::OneOff => out.push_str("null"),
        Kind::Persistent(identity) => {
            out.push_str("{\"agent\":");
            write_json_string(out, identity.agent.as_str());
            out.push_str(",\"instructions\":");
            write_json_string(out, identity.instructions.as_str());
            out.push('}');
        }
    }
    out.push_str(",\"phase\":");
    write_json_string(out, child.phase.label());
    write!(out, ",\"work_generation\":{},\"active\":", child.work_generation)
        .map_err(|_| RegistryCodecError::InvalidState)?;
    match child.active.as_ref() {
        Some(active) => render_active(out, active)?,
        None => out.push_str("null"),
    }
    out.push_str(",\"last_work_id\":");
    write_optional_string(out, child.last_work_id.as_deref());
    out.push_str(",\"last_request_fingerprint\":");
    if let Some(fingerprint) = child.last_request_fingerprint {
        write_json_string(out, &trogonai_harness_types::hex::encode(fingerprint.as_bytes()));
    } else {
        out.push_str("null");
    }
    out.push_str(",\"last_outcome\":");
    write_optional_string(out, child.last_outcome.map(WorkOutcome::label));
    out.push_str(",\"last_failure\":");
    write_optional_string(out, child.last_failure.as_ref().map(ModelFailureDiagnostic::as_str));
    out.push('}');
    Ok(())
}

fn render_active(out: &mut String, active: &ActiveWork) -> Result<(), RegistryCodecError> {
    out.push_str("{\"id\":");
    write_json_string(out, &active.id);
    out.push_str(",\"request_fingerprint\":\"");
    out.push_str(&trogonai_harness_types::hex::encode(
        active.request_fingerprint.as_bytes(),
    ));
    out.push_str("\",\"message\":");
    write_json_string(out, &active.message);
    out.push_str(",\"root_user_intent_context\":");
    write_json_string(out, &active.root_user_intent_context);
    out.push_str(",\"root_user_messages\":[");
    for (index, message) in active.root_user_messages.iter().enumerate() {
        if index != 0 {
            out.push(',');
        }
        write_json_string(out, message);
    }
    write!(
        out,
        "],\"root_user_evidence_complete\":{},\"permission_mode\":\"{}\",\"created_at_ms\":{}}}",
        active.root_user_evidence_complete,
        active.permission_mode.label(),
        active.created_at_ms
    )
    .map_err(|_| RegistryCodecError::InvalidState)?;
    Ok(())
}

fn parse_child(value: &serde_json::Value, version: u64) -> Result<Child, RegistryCodecError> {
    let source = object(value)?;
    if version == SCHEMA_VERSION {
        exact_fields(
            source,
            &[
                "id",
                "kind",
                "persistent",
                "phase",
                "work_generation",
                "active",
                "last_work_id",
                "last_request_fingerprint",
                "last_outcome",
                "last_failure",
            ],
        )?;
    } else {
        exact_fields(
            source,
            &[
                "id",
                "kind",
                "persistent",
                "phase",
                "work_generation",
                "active",
                "last_work_id",
                "last_request_fingerprint",
                "last_outcome",
            ],
        )?;
    }
    let failure = if version == SCHEMA_VERSION {
        optional_string(source, "last_failure")?
            .map(|raw| {
                if raw.is_empty() || raw.len() > ModelFailureDiagnostic::MAX_BYTES || !is_terminal_safe(raw.as_bytes())
                {
                    Err(RegistryCodecError::InvalidState)
                } else {
                    Ok(ModelFailureDiagnostic::new(raw))
                }
            })
            .transpose()?
    } else {
        None
    };
    let id_value = string(source, "id")?;
    validate_id(id_value).map_err(|_| RegistryCodecError::InvalidState)?;
    let kind_name = string(source, "kind")?;
    let phase = parse_phase(string(source, "phase")?)?;
    let persistent_value = source.get("persistent").ok_or(RegistryCodecError::InvalidState)?;
    let kind = if kind_name == "one_off" {
        if !persistent_value.is_null() {
            return Err(RegistryCodecError::InvalidState);
        }
        Kind::OneOff
    } else if kind_name == "persistent" {
        Kind::Persistent(parse_persistent(persistent_value)?)
    } else {
        return Err(RegistryCodecError::InvalidState);
    };
    let active = match source.get("active") {
        Some(active_value) if active_value.is_null() => None,
        Some(active_value) => Some(parse_active(active_value)?),
        None => return Err(RegistryCodecError::InvalidState),
    };
    Ok(Child {
        id: SessionId::new(id_value).map_err(|_| RegistryCodecError::InvalidState)?,
        kind,
        phase,
        work_generation: unsigned(source, "work_generation")?,
        active,
        last_work_id: optional_string(source, "last_work_id")?.map(str::to_owned),
        last_request_fingerprint: optional_string(source, "last_request_fingerprint")?
            .map(parse_fingerprint)
            .transpose()?,
        last_outcome: optional_string(source, "last_outcome")?
            .map(parse_outcome)
            .transpose()?,
        last_failure: failure,
    })
}

fn parse_persistent(value: &serde_json::Value) -> Result<PersistentIdentity, RegistryCodecError> {
    let source = object(value)?;
    exact_fields(source, &["agent", "instructions"])?;
    let agent = string(source, "agent")?;
    let instructions = string(source, "instructions")?;
    if !valid_agent_name(agent) || !valid_instructions(instructions) {
        return Err(RegistryCodecError::InvalidState);
    }
    Ok(PersistentIdentity {
        agent: agent.to_owned(),
        instructions: instructions.to_owned(),
    })
}

fn parse_active(value: &serde_json::Value) -> Result<ActiveWork, RegistryCodecError> {
    let source = object(value)?;
    exact_fields(
        source,
        &[
            "id",
            "request_fingerprint",
            "message",
            "root_user_intent_context",
            "root_user_messages",
            "root_user_evidence_complete",
            "permission_mode",
            "created_at_ms",
        ],
    )?;
    let messages_value = source
        .get("root_user_messages")
        .ok_or(RegistryCodecError::InvalidState)?;
    let Some(messages_array) = messages_value.as_array() else {
        return Err(RegistryCodecError::InvalidState);
    };
    if messages_array.len() > MAX_ADMISSION_ITEMS {
        return Err(RegistryCodecError::InvalidState);
    }
    let root_user_messages = messages_array
        .iter()
        .map(|message| {
            message
                .as_str()
                .ok_or(RegistryCodecError::InvalidState)
                .map(str::to_owned)
        })
        .collect::<Result<_, _>>()?;
    let evidence = source
        .get("root_user_evidence_complete")
        .ok_or(RegistryCodecError::InvalidState)?;
    let Some(evidence_complete) = evidence.as_bool() else {
        return Err(RegistryCodecError::InvalidState);
    };
    let created = source.get("created_at_ms").ok_or(RegistryCodecError::InvalidState)?;
    let Some(created_at_ms) = created.as_i64() else {
        return Err(RegistryCodecError::InvalidState);
    };
    Ok(ActiveWork {
        id: string(source, "id")?.to_owned(),
        request_fingerprint: parse_fingerprint(string(source, "request_fingerprint")?)?,
        message: string(source, "message")?.to_owned(),
        root_user_intent_context: string(source, "root_user_intent_context")?.to_owned(),
        root_user_messages,
        root_user_evidence_complete: evidence_complete,
        permission_mode: parse_permission_mode(string(source, "permission_mode")?)?,
        created_at_ms,
    })
}

fn validate_registry(registry: &Registry) -> Result<(), RegistryCodecError> {
    for (index, child) in registry.children.iter().enumerate() {
        match &child.kind {
            Kind::OneOff => {}
            Kind::Persistent(identity) => {
                if !valid_agent_name(&identity.agent) || !valid_instructions(&identity.instructions) {
                    return Err(RegistryCodecError::InvalidState);
                }
            }
        }
        let active = child.active.is_some();
        let running = matches!(child.phase, Phase::Running | Phase::AwaitingApproval);
        if running != active {
            return Err(RegistryCodecError::InvalidState);
        }
        if let Some(failure) = child.last_failure.as_ref()
            && (child.last_outcome != Some(WorkOutcome::Failed)
                || child.last_work_id.is_none()
                || failure.as_str().is_empty()
                || !is_terminal_safe(failure.as_str().as_bytes()))
        {
            return Err(RegistryCodecError::InvalidState);
        }
        for prior in &registry.children[..index] {
            if prior.id == child.id {
                return Err(RegistryCodecError::InvalidState);
            }
            if let (Some(agent), Some(prior_agent)) = (child.agent_name(), prior.agent_name())
                && agent == prior_agent
            {
                return Err(RegistryCodecError::InvalidState);
            }
        }
    }
    Ok(())
}

fn object(value: &serde_json::Value) -> Result<&serde_json::Map<String, serde_json::Value>, RegistryCodecError> {
    value.as_object().ok_or(RegistryCodecError::InvalidState)
}

fn exact_fields(
    source: &serde_json::Map<String, serde_json::Value>,
    allowed: &[&str],
) -> Result<(), RegistryCodecError> {
    if source.len() != allowed.len() {
        return Err(RegistryCodecError::InvalidState);
    }
    for key in source.keys() {
        if !allowed.iter().any(|name| name == key) {
            return Err(RegistryCodecError::InvalidState);
        }
    }
    Ok(())
}

fn string<'value>(
    source: &'value serde_json::Map<String, serde_json::Value>,
    name: &str,
) -> Result<&'value str, RegistryCodecError> {
    source
        .get(name)
        .and_then(serde_json::Value::as_str)
        .ok_or(RegistryCodecError::InvalidState)
}

fn optional_string<'value>(
    source: &'value serde_json::Map<String, serde_json::Value>,
    name: &str,
) -> Result<Option<&'value str>, RegistryCodecError> {
    match source.get(name) {
        Some(value) if value.is_null() => Ok(None),
        Some(value) => value.as_str().map(Some).ok_or(RegistryCodecError::InvalidState),
        None => Err(RegistryCodecError::InvalidState),
    }
}

fn unsigned(source: &serde_json::Map<String, serde_json::Value>, name: &str) -> Result<u64, RegistryCodecError> {
    let value = source.get(name).ok_or(RegistryCodecError::InvalidState)?;
    let Some(integer) = value.as_i64() else {
        return Err(RegistryCodecError::InvalidState);
    };
    if integer < 0 {
        return Err(RegistryCodecError::InvalidState);
    }
    u64::try_from(integer).map_err(|_| RegistryCodecError::InvalidState)
}

fn parse_fingerprint(raw: &str) -> Result<ContentHash, RegistryCodecError> {
    ContentHash::parse(raw).ok_or(RegistryCodecError::InvalidState)
}

fn parse_phase(raw: &str) -> Result<Phase, RegistryCodecError> {
    match raw {
        "idle" => Ok(Phase::Idle),
        "running" => Ok(Phase::Running),
        "awaiting_approval" => Ok(Phase::AwaitingApproval),
        "interrupted" => Ok(Phase::Interrupted),
        "finished" => Ok(Phase::Finished),
        _ => Err(RegistryCodecError::InvalidState),
    }
}

fn parse_outcome(raw: &str) -> Result<WorkOutcome, RegistryCodecError> {
    match raw {
        "completed" => Ok(WorkOutcome::Completed),
        "failed" => Ok(WorkOutcome::Failed),
        "cancelled" => Ok(WorkOutcome::Cancelled),
        "interrupted" => Ok(WorkOutcome::Interrupted),
        _ => Err(RegistryCodecError::InvalidState),
    }
}

fn parse_permission_mode(raw: &str) -> Result<PermissionMode, RegistryCodecError> {
    match raw {
        "ask" => Ok(PermissionMode::Ask),
        "auto" => Ok(PermissionMode::Auto),
        "yolo" => Ok(PermissionMode::Yolo),
        _ => Err(RegistryCodecError::InvalidState),
    }
}

pub(crate) fn write_json_string(out: &mut String, value: &str) {
    let encoded = serde_json::Value::String(value.to_owned());
    let _ = write!(out, "{encoded}");
}

pub(crate) fn write_optional_string(out: &mut String, value: Option<impl AsRef<str>>) {
    match value {
        Some(text) => write_json_string(out, text.as_ref()),
        None => out.push_str("null"),
    }
}

/// Why the children lock could not be taken.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreLockError {
    /// Another writer holds the lock within the deadline.
    #[error("children lock busy")]
    Busy,
    /// The host does not support advisory locks.
    #[error("children lock unsupported")]
    Unsupported,
    /// The hold refused.
    #[error(transparent)]
    Child(#[from] ChildStoreError),
}

/// Why a persisted registry could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreLoadError {
    /// The JSON did not match the contract.
    #[error("invalid children state")]
    Invalid,
    /// The file held more than the runtime will read.
    #[error("children state too large")]
    TooLarge,
    /// The schema version is not supported.
    #[error("unsupported children schema")]
    UnsupportedSchema,
    /// The hold refused.
    #[error(transparent)]
    Child(#[from] ChildStoreError),
}

impl From<RegistryCodecError> for StoreLoadError {
    fn from(error: RegistryCodecError) -> Self {
        match error {
            RegistryCodecError::InvalidState | RegistryCodecError::InvalidParentId => Self::Invalid,
            RegistryCodecError::UnsupportedSchema => Self::UnsupportedSchema,
        }
    }
}

/// Why a registry could not be filed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StoreSaveError {
    /// The registry names a different parent than this hold expects.
    #[error("invalid parent id")]
    IdentityMismatch,
    /// The in-memory registry could not be encoded.
    #[error("invalid children state")]
    Invalid,
    /// The encoded registry exceeds the byte ceiling.
    #[error("children state too large")]
    TooLarge,
    /// The hold refused.
    #[error(transparent)]
    Child(#[from] ChildStoreError),
}

/// The parent's persisted registry of managed children.
///
/// A borrow of the session's managed children rather than a thing of its own.
/// The parent it is expected to describe travels with the hold so that another
/// parent's registry is refused on the way in as well as on the way out.
#[derive(Debug)]
pub struct Store<'a> {
    capability: &'a mut SessionChildCapability,
    expected_parent_id: SessionId,
}

impl<'a> Store<'a> {
    /// The registry of the parent this hold reaches.
    #[must_use]
    pub const fn new(capability: &'a mut SessionChildCapability, expected_parent_id: SessionId) -> Self {
        Self {
            capability,
            expected_parent_id,
        }
    }

    /// The parent id this store reads and writes under.
    #[must_use]
    pub fn parent_id(&self) -> &SessionId {
        &self.expected_parent_id
    }

    /// Takes the lock a writer must hold to change the registry.
    ///
    /// # Errors
    ///
    /// Returns [`StoreLockError::Busy`] when another writer holds it within the
    /// deadline, [`StoreLockError::Unsupported`] when the machine has no such
    /// lock, and [`StoreLockError::Child`] when the hold refuses.
    pub async fn acquire_lock(
        &mut self,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
    ) -> Result<PrivateFileLock, StoreLockError> {
        match self
            .capability
            .acquire_timed_advisory_lock(
                ManagedChildKind::SubagentControl,
                &lock_name(),
                LOCK_DEADLINE,
                clock,
                timer,
                cancel,
            )
            .await
        {
            Ok(lock) => Ok(lock),
            Err(ChildStoreError::LockBusy) => Err(StoreLockError::Busy),
            Err(ChildStoreError::LockUnsupported) => Err(StoreLockError::Unsupported),
            Err(error) => Err(StoreLockError::Child(error)),
        }
    }

    /// The registry, or an empty one when this parent has never had one written.
    ///
    /// # Errors
    ///
    /// Returns [`StoreLoadError::Invalid`] when what is filed there is not a
    /// registry or names another parent, [`StoreLoadError::UnsupportedSchema`]
    /// when it was written by a later runtime, [`StoreLoadError::TooLarge`] when it
    /// holds more than the runtime will read, and [`StoreLoadError::Child`] when the
    /// hold refuses.
    pub async fn load(&mut self) -> Result<Registry, StoreLoadError> {
        let file = match self
            .capability
            .open_file_read_only(ManagedChildKind::SubagentControl, &state_name())
            .await
        {
            Ok(file) => file,
            Err(ChildStoreError::NotFound) => {
                return Registry::new(self.expected_parent_id.as_str()).map_err(|_| StoreLoadError::Invalid);
            }
            Err(error) => return Err(StoreLoadError::Child(error)),
        };
        let bytes = match file.read_to_end(MAX_STATE_BYTES).await {
            Ok(bytes) => bytes,
            Err(ChildStoreError::Host(HostFailureError::TooLarge)) => {
                return Err(StoreLoadError::TooLarge);
            }
            Err(error) => return Err(StoreLoadError::Child(error)),
        };
        parse_registry(
            std::str::from_utf8(&bytes).map_err(|_| StoreLoadError::Invalid)?,
            self.expected_parent_id.as_str(),
        )
        .map_err(StoreLoadError::from)
    }

    /// Files the registry, replacing whatever was there.
    ///
    /// # Errors
    ///
    /// Returns [`StoreSaveError::IdentityMismatch`] when the registry is
    /// another parent's, [`StoreSaveError::TooLarge`] when the encoded registry
    /// exceeds the ceiling, and [`StoreSaveError::Child`] when the write
    /// refuses.
    pub async fn save(&mut self, registry: &Registry) -> Result<(), StoreSaveError> {
        if registry.parent_id != self.expected_parent_id {
            return Err(StoreSaveError::IdentityMismatch);
        }
        let bytes = render_registry(registry).map_err(|_| StoreSaveError::Invalid);
        let bytes = bytes?;
        if bytes.len() > MAX_STATE_BYTES {
            return Err(StoreSaveError::TooLarge);
        }
        self.capability
            .atomic_replace(ManagedChildKind::SubagentControl, &state_name(), bytes.as_bytes())
            .await?;
        Ok(())
    }
}

fn state_name() -> ManagedName {
    const { ManagedName::from_static(STATE_FILE) }
}

fn lock_name() -> ManagedName {
    const { ManagedName::from_static(LOCK_FILE) }
}

#[cfg(test)]
mod tests;
