//! The rules a person confirmed during this session.
//!
//! Every rule carries the generation it was written at, and a change names the
//! generation it expected to find. Two surfaces answering the same prompt at
//! once is the case that matters: the second one is told its answer is
//! [`ApplyOutcome::Stale`] rather than silently overwriting the first.

use std::fmt;
use std::num::NonZeroU64;

use thiserror::Error;

mod constants;
pub use constants::{LEGACY_SCHEMA_VERSION, MAX_DISPLAY_IDENTITY_BYTES, MAX_IDENTITY_BYTES, MAX_RULES, SCHEMA_VERSION};

/// Why a stretch of bytes cannot identify a rule.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum IdentityError {
    /// Nothing to identify.
    #[error("a permission rule identity cannot be empty")]
    Empty,
    /// Longer than the ceiling for its kind.
    #[error("a permission rule identity of {bytes} bytes exceeds the {ceiling} byte ceiling")]
    TooLong {
        /// How long the identity was.
        bytes: usize,
        /// The ceiling it passed.
        ceiling: usize,
    },
}

macro_rules! identity {
    ($(#[$meta:meta])* $name:ident, $ceiling:expr) => {
        $(#[$meta])*
        #[derive(Clone, PartialEq, Eq, Hash)]
        pub struct $name(Vec<u8>);

        impl $name {
            /// The ceiling on this identity's length.
            pub const CEILING_BYTES: usize = $ceiling;

            /// Accepts bytes that identify something, refusing the two lengths
            /// that cannot.
            ///
            /// Bytes rather than text: an identity is built from what a caller
            /// asked for, and a path or a command line is not required to be
            /// UTF-8 on any platform the runtime runs on.
            pub fn new(bytes: impl Into<Vec<u8>>) -> Result<Self, IdentityError> {
                let bytes = bytes.into();
                if bytes.is_empty() {
                    return Err(IdentityError::Empty);
                }
                if bytes.len() > Self::CEILING_BYTES {
                    return Err(IdentityError::TooLong {
                        bytes: bytes.len(),
                        ceiling: Self::CEILING_BYTES,
                    });
                }
                Ok(Self(bytes))
            }

            /// The identity as bytes.
            #[must_use]
            pub fn as_bytes(&self) -> &[u8] {
                &self.0
            }

            /// The identity as text, when it is text.
            #[must_use]
            pub fn text(&self) -> Option<&str> {
                std::str::from_utf8(&self.0).ok()
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                match self.text() {
                    Some(text) => write!(formatter, "{}({text:?})", stringify!($name)),
                    None => write!(formatter, "{}({} bytes)", stringify!($name), self.0.len()),
                }
            }
        }
    };
}

identity!(
    /// What a rule is keyed by: the exact bytes two calls have to agree on for
    /// one answer to cover both.
    RuleIdentity,
    MAX_IDENTITY_BYTES
);

identity!(
    /// What a rule is shown as, which is for a person to read and never to
    /// match on.
    DisplayIdentity,
    MAX_DISPLAY_IDENTITY_BYTES
);

/// What kind of thing a confirmed rule answers for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuleKind {
    /// A command line.
    Command,
    /// A write to a path.
    FileMutation,
    /// A call to a tool that takes structured arguments.
    StructuredTool,
}

impl RuleKind {
    /// All supported values in stable enumeration order.
    pub const ALL: [Self; 3] = [Self::Command, Self::FileMutation, Self::StructuredTool];

    /// The name this kind is written under in a session file.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::FileMutation => "file_mutation",
            Self::StructuredTool => "structured_tool",
        }
    }

    /// The kind a session file named, if it named one.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.label() == raw)
    }
}

impl fmt::Display for RuleKind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// What a confirmed rule is keyed by.
///
/// The kind is part of the key, not a label on it: the same bytes mean different
/// things asked of a command and asked of a path, and a rule that answered for
/// both would answer one of them wrongly.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RuleKey {
    kind: RuleKind,
    canonical: RuleIdentity,
}

impl RuleKey {
    /// A key over what a call canonically is.
    #[must_use]
    pub const fn new(kind: RuleKind, canonical: RuleIdentity) -> Self {
        Self { kind, canonical }
    }

    /// What kind of thing this key is about.
    #[must_use]
    pub const fn kind(&self) -> RuleKind {
        self.kind
    }

    /// The bytes this key matches on.
    #[must_use]
    pub const fn canonical(&self) -> &RuleIdentity {
        &self.canonical
    }
}

/// Which rule, for the length of one session.
///
/// An id is the generation the rule was first written at, which is why it is
/// never zero and never rises above the state's next generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RuleId(NonZeroU64);

impl RuleId {
    /// The rule identified by a generation.
    #[must_use]
    pub const fn new(generation: NonZeroU64) -> Self {
        Self(generation)
    }

    /// The number this id is written as.
    #[must_use]
    pub const fn get(self) -> NonZeroU64 {
        self.0
    }
}

impl fmt::Display for RuleId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

/// What a person confirmed.
///
/// Two values, not three: a rule exists because somebody answered, and "ask"
/// is what the absence of a rule already says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ConfirmedDecision {
    /// Go ahead without asking again.
    Allow,
    /// Refuse without asking again.
    Deny,
}

impl ConfirmedDecision {
    /// The name this decision is written under in a session file.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
        }
    }

    /// The decision a session file named, if it named one.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "allow" => Some(Self::Allow),
            "deny" => Some(Self::Deny),
            _ => None,
        }
    }
}

impl fmt::Display for ConfirmedDecision {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// One rule a person confirmed during this session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRule {
    id: RuleId,
    key: RuleKey,
    display_identity: DisplayIdentity,
    decision: ConfirmedDecision,
    generation: NonZeroU64,
}

impl SessionRule {
    /// A rule as some earlier session recorded it.
    ///
    /// This is how a session file becomes rules again. Nothing here says the
    /// rule belongs in any particular session; that is
    /// [`SessionPermissions::from_rules`], which is the only way a set of these
    /// becomes a state.
    #[must_use]
    pub const fn new(
        id: RuleId,
        key: RuleKey,
        display_identity: DisplayIdentity,
        decision: ConfirmedDecision,
        generation: NonZeroU64,
    ) -> Self {
        Self {
            id,
            key,
            display_identity,
            decision,
            generation,
        }
    }

    /// Which rule this is.
    #[must_use]
    pub const fn id(&self) -> RuleId {
        self.id
    }

    /// What it is keyed by.
    #[must_use]
    pub const fn key(&self) -> &RuleKey {
        &self.key
    }

    /// What it is shown as.
    #[must_use]
    pub const fn display_identity(&self) -> &DisplayIdentity {
        &self.display_identity
    }

    /// What was decided.
    #[must_use]
    pub const fn decision(&self) -> ConfirmedDecision {
        self.decision
    }

    /// The generation it was last written at.
    #[must_use]
    pub const fn generation(&self) -> NonZeroU64 {
        self.generation
    }
}

/// Setting a rule, whether it exists yet or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetRule {
    /// What the rule is keyed by.
    pub key: RuleKey,
    /// What the rule is shown as.
    pub display_identity: DisplayIdentity,
    /// What was decided.
    pub decision: ConfirmedDecision,
    /// The generation the caller expected to find, and nothing when the caller
    /// expected no rule at all.
    pub expected_generation: Option<NonZeroU64>,
}

/// Withdrawing a rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RevokeRule {
    /// Which rule to withdraw.
    pub id: RuleId,
    /// The generation the caller expected to find.
    pub expected_generation: NonZeroU64,
}

/// A change a person confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfirmedRuleEvent {
    /// Set a rule.
    Set(SetRule),
    /// Withdraw a rule.
    Revoke(RevokeRule),
}

/// What happened to a change, without the state it produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApplyStatus {
    /// The change landed.
    Applied,
    /// Somebody else changed the rule first.
    Stale,
    /// The session is holding as many rules as it may.
    Full,
    /// The change cannot be represented.
    Invalid,
}

impl ApplyStatus {
    /// How this outcome is named.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Stale => "stale",
            Self::Full => "full",
            Self::Invalid => "invalid",
        }
    }
}

impl fmt::Display for ApplyStatus {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

/// What happened to a change.
///
/// [`Self::Invalid`] has one reachable cause left: a session that has issued every generation a
/// `u64` can count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyOutcome {
    /// The change landed, and this is what the session holds now.
    Applied(SessionPermissions),
    /// Somebody else changed the rule first, so nothing was written.
    Stale,
    /// The session is holding as many rules as it may.
    Full,
    /// The change cannot be represented.
    Invalid,
}

impl ApplyOutcome {
    /// What happened, without the state.
    #[must_use]
    pub const fn status(&self) -> ApplyStatus {
        match self {
            Self::Applied(_) => ApplyStatus::Applied,
            Self::Stale => ApplyStatus::Stale,
            Self::Full => ApplyStatus::Full,
            Self::Invalid => ApplyStatus::Invalid,
        }
    }

    /// The state the change produced, if it landed.
    #[must_use]
    pub fn applied(self) -> Option<SessionPermissions> {
        match self {
            Self::Applied(state) => Some(state),
            _ => None,
        }
    }
}

/// Why a set of rules read from a file is not a session's permission state.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum StateError {
    /// More rules than a session may hold.
    #[error("{count} confirmed rules exceeds the ceiling of {MAX_RULES}")]
    TooManyRules {
        /// How many rules were offered.
        count: usize,
    },
    /// A rule was written at a generation the session has not issued.
    #[error("rule {id} was written at generation {generation}, which is not below {next}")]
    GenerationNotIssued {
        /// The rule.
        id: RuleId,
        /// The generation it claims.
        generation: NonZeroU64,
        /// The generation the session would issue next.
        next: NonZeroU64,
    },
    /// A rule claims to have been written before it was created.
    #[error("rule {id} was written at generation {generation}, which is before it existed")]
    WrittenBeforeCreated {
        /// The rule.
        id: RuleId,
        /// The generation it claims to have been written at.
        generation: NonZeroU64,
    },
    /// Two rules share an id.
    #[error("rule {id} is listed more than once")]
    DuplicateId {
        /// The id both rules claim.
        id: RuleId,
    },
    /// Two rules answer for the same call.
    #[error("two rules answer for the same {kind}")]
    DuplicateKey {
        /// What both rules are about.
        kind: RuleKind,
    },
}

/// Why a permission state cannot be migrated.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MigrationError {
    /// The state does not match the schema version it claims.
    #[error("the permission state is invalid for schema version {expected}")]
    InvalidState {
        /// The version the caller expected.
        expected: u8,
    },
    /// A command identity could not be read.
    #[error(transparent)]
    Identity(#[from] IdentityError),
    /// The rules do not describe one session.
    #[error(transparent)]
    State(#[from] StateError),
}

/// The rules a person confirmed during this session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPermissions {
    schema_version: u8,
    next_generation: NonZeroU64,
    rules: Vec<SessionRule>,
}

impl Default for SessionPermissions {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            next_generation: NonZeroU64::MIN,
            rules: Vec::new(),
        }
    }
}

impl SessionPermissions {
    /// A session nobody has answered a prompt in yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The state a set of rules read from a file describes.
    ///
    /// Every rule has to have been written at a generation this session issued, no two rules
    /// may share an id, and no two may answer for the same call: a duplicate key is two answers
    /// to one question, and which of them wins would come down to the order a file happened to
    /// list them in.
    pub fn from_rules(next_generation: NonZeroU64, rules: Vec<SessionRule>) -> Result<Self, StateError> {
        validate_rule_set(next_generation, &rules)?;
        Ok(Self {
            schema_version: SCHEMA_VERSION,
            next_generation,
            rules,
        })
    }

    /// Builds a session's permission state from parts read from a file, keeping
    /// the schema version the file named.
    ///
    /// Used when a caller has already validated the version separately, such as
    /// before migrating schema 1 into schema 2.
    pub fn from_rules_with_version(
        schema_version: u8,
        next_generation: NonZeroU64,
        rules: Vec<SessionRule>,
    ) -> Result<Self, StateError> {
        validate_rule_set(next_generation, &rules)?;
        Ok(Self {
            schema_version,
            next_generation,
            rules,
        })
    }

    /// The schema version this state is written under.
    #[must_use]
    pub const fn schema_version(&self) -> u8 {
        self.schema_version
    }

    /// Every rule, in the order they were written.
    #[must_use]
    pub fn rules(&self) -> &[SessionRule] {
        &self.rules
    }

    /// The generation the next change will be written at.
    #[must_use]
    pub const fn next_generation(&self) -> NonZeroU64 {
        self.next_generation
    }

    /// The state this one becomes once a confirmed change is applied.
    ///
    /// The state this is called on is left alone whatever the answer, which is
    /// the point: a caller installs the new state or reports why there is none,
    /// and never has to undo half a change.
    #[must_use]
    pub fn apply(&self, event: &ConfirmedRuleEvent) -> ApplyOutcome {
        match event {
            ConfirmedRuleEvent::Set(set) => self.apply_set(set),
            ConfirmedRuleEvent::Revoke(revoke) => self.apply_revoke(*revoke),
        }
    }

    fn apply_set(&self, event: &SetRule) -> ApplyOutcome {
        let Some(next_generation) = self.next_generation.checked_add(1) else {
            return ApplyOutcome::Invalid;
        };

        if let Some(index) = self.rules.iter().position(|rule| rule.key == event.key) {
            if event.expected_generation != Some(self.rules[index].generation) {
                return ApplyOutcome::Stale;
            }
            let mut next = self.clone();
            let rule = &mut next.rules[index];
            rule.display_identity = event.display_identity.clone();
            rule.decision = event.decision;
            rule.generation = self.next_generation;
            next.next_generation = next_generation;
            return ApplyOutcome::Applied(next);
        }

        if event.expected_generation.is_some() {
            return ApplyOutcome::Stale;
        }
        if self.rules.len() >= MAX_RULES {
            return ApplyOutcome::Full;
        }

        let mut next = self.clone();
        next.rules.push(SessionRule {
            id: RuleId::new(self.next_generation),
            key: event.key.clone(),
            display_identity: event.display_identity.clone(),
            decision: event.decision,
            generation: self.next_generation,
        });
        next.next_generation = next_generation;
        ApplyOutcome::Applied(next)
    }

    fn apply_revoke(&self, event: RevokeRule) -> ApplyOutcome {
        let Some(index) = self.rules.iter().position(|rule| rule.id == event.id) else {
            return ApplyOutcome::Stale;
        };
        if self.rules[index].generation != event.expected_generation {
            return ApplyOutcome::Stale;
        }
        let Some(next_generation) = self.next_generation.checked_add(1) else {
            return ApplyOutcome::Invalid;
        };
        let mut next = self.clone();
        next.rules.remove(index);
        next.next_generation = next_generation;
        ApplyOutcome::Applied(next)
    }

    /// The rule with this id.
    #[must_use]
    pub fn rule_for_id(&self, id: RuleId) -> Option<&SessionRule> {
        self.rules.iter().find(|rule| rule.id == id)
    }

    /// The rule keyed by this call.
    #[must_use]
    pub fn rule_for_key(&self, key: &RuleKey) -> Option<&SessionRule> {
        self.rules.iter().find(|rule| &rule.key == key)
    }

    /// What this session already decided about a call.
    #[must_use]
    pub fn decide(&self, key: &RuleKey) -> Option<ConfirmedDecision> {
        Some(self.rule_for_key(key)?.decision)
    }

    /// The state to hand a child that was delegated only some of these rules.
    ///
    /// Every denial travels: a child of a session may not do what the session
    /// itself was refused. An allowance travels only if it was named, so a
    /// subagent starts with the authority somebody granted it and not with
    /// everything its parent accumulated.
    #[must_use]
    pub fn project_for_child(&self, delegated_allow_keys: &[RuleKey]) -> Self {
        Self {
            schema_version: self.schema_version,
            next_generation: self.next_generation,
            rules: self
                .rules
                .iter()
                .filter(|rule| rule.decision == ConfirmedDecision::Deny || delegated_allow_keys.contains(&rule.key))
                .cloned()
                .collect(),
        }
    }
}

fn validate_rule_set(next_generation: NonZeroU64, rules: &[SessionRule]) -> Result<(), StateError> {
    if rules.len() > MAX_RULES {
        return Err(StateError::TooManyRules { count: rules.len() });
    }
    for (index, rule) in rules.iter().enumerate() {
        if rule.id.get() > rule.generation {
            return Err(StateError::WrittenBeforeCreated {
                id: rule.id,
                generation: rule.generation,
            });
        }
        if rule.generation >= next_generation || rule.id.get() >= next_generation {
            return Err(StateError::GenerationNotIssued {
                id: rule.id,
                generation: rule.generation,
                next: next_generation,
            });
        }
        for prior in &rules[..index] {
            if prior.id == rule.id {
                return Err(StateError::DuplicateId { id: rule.id });
            }
            if prior.key == rule.key {
                return Err(StateError::DuplicateKey { kind: rule.key.kind() });
            }
        }
    }
    Ok(())
}

/// Checks that a state matches the schema version and rule invariants the
/// reference enforces before migration or persistence.
///
/// # Errors
///
/// Returns [`MigrationError::InvalidState`] when the state's version does not
/// match, or [`MigrationError::State`] when its rules could not have come from
/// one session.
pub fn validate_schema(state: &SessionPermissions, expected_version: u8) -> Result<(), MigrationError> {
    if state.schema_version != expected_version || state.next_generation.get() == 0 {
        return Err(MigrationError::InvalidState {
            expected: expected_version,
        });
    }
    validate_rule_set(state.next_generation, state.rules()).map_err(MigrationError::from)
}

fn write_identity_field(out: &mut Vec<u8>, value: &[u8]) -> Result<(), IdentityError> {
    let length = u64::try_from(value.len()).map_err(|_| IdentityError::TooLong {
        bytes: value.len(),
        ceiling: MAX_IDENTITY_BYTES,
    })?;
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(value);
    Ok(())
}

fn read_identity_field<'canonical>(
    canonical: &'canonical [u8],
    offset: &mut usize,
) -> Result<&'canonical [u8], IdentityError> {
    let length_end = offset
        .checked_add(std::mem::size_of::<u64>())
        .ok_or(IdentityError::Empty)?;
    if length_end > canonical.len() {
        return Err(IdentityError::Empty);
    }
    let length = u64::from_be_bytes(canonical[*offset..length_end].try_into().expect("u64 field width"));
    let length = usize::try_from(length).map_err(|_| IdentityError::TooLong {
        bytes: canonical.len(),
        ceiling: MAX_IDENTITY_BYTES,
    })?;
    let value_end = length_end.checked_add(length).ok_or(IdentityError::Empty)?;
    if value_end > canonical.len() {
        return Err(IdentityError::Empty);
    }
    let value = &canonical[length_end..value_end];
    *offset = value_end;
    Ok(value)
}

struct V1CommandIdentity<'canonical> {
    command: &'canonical [u8],
    cwd: &'canonical [u8],
    background: &'canonical [u8],
    backend: &'canonical [u8],
    target_os: &'canonical [u8],
}

fn parse_v1_command_identity(canonical: &[u8]) -> Result<V1CommandIdentity<'_>, IdentityError> {
    let mut offset = 0;
    if read_identity_field(canonical, &mut offset)? != b"trogonai-permission-state-v1" {
        return Err(IdentityError::Empty);
    }
    let command = read_identity_field(canonical, &mut offset)?;
    let cwd = read_identity_field(canonical, &mut offset)?;
    let background = read_identity_field(canonical, &mut offset)?;
    let backend = read_identity_field(canonical, &mut offset)?;
    let target_os = read_identity_field(canonical, &mut offset)?;
    let _restricted = read_identity_field(canonical, &mut offset)?;
    if offset != canonical.len()
        || command.is_empty()
        || cwd.is_empty()
        || target_os.is_empty()
        || (background != b"foreground" && background != b"background")
    {
        return Err(IdentityError::Empty);
    }
    Ok(V1CommandIdentity {
        command,
        cwd,
        background,
        backend,
        target_os,
    })
}

/// Builds the schema-2 key for a command line.
///
/// Provenance-bearing fields from schema 1 except the sandbox backend, which
/// migration drops from the key once a rule is eligible to survive.
///
/// # Errors
///
/// Returns [`IdentityError`] when any field does not fit what a rule may be
/// keyed by.
pub fn command_key_v2(command: &str, cwd: &str, background: &str, target_os: &str) -> Result<RuleKey, IdentityError> {
    let mut canonical = Vec::new();
    write_identity_field(&mut canonical, b"trogonai-permission-state-v2")?;
    write_identity_field(&mut canonical, command.as_bytes())?;
    write_identity_field(&mut canonical, cwd.as_bytes())?;
    write_identity_field(&mut canonical, background.as_bytes())?;
    write_identity_field(&mut canonical, target_os.as_bytes())?;
    Ok(RuleKey::new(RuleKind::Command, RuleIdentity::new(canonical)?))
}

fn candidate_supplies_display(candidate: &SessionRule, current: &SessionRule) -> bool {
    candidate.generation() > current.generation()
        || (candidate.generation() == current.generation()
            && candidate.display_identity().as_bytes() < current.display_identity().as_bytes())
}

fn merge_migration_candidate(
    migrated: &mut SessionPermissions,
    source: SessionRule,
    key: RuleKey,
) -> Result<(), IdentityError> {
    if let Some(index) = migrated.rules.iter().position(|rule| rule.key == key) {
        let current = &mut migrated.rules[index];
        if current.decision() == ConfirmedDecision::Deny && source.decision() == ConfirmedDecision::Allow {
            return Ok(());
        }
        if current.decision() == ConfirmedDecision::Allow && source.decision() == ConfirmedDecision::Deny {
            *current = SessionRule::new(
                source.id(),
                key,
                source.display_identity().clone(),
                ConfirmedDecision::Deny,
                source.generation(),
            );
            return Ok(());
        }
        if candidate_supplies_display(&source, current) {
            current.display_identity = source.display_identity().clone();
        }
        if source.id().get() < current.id().get() {
            current.id = source.id();
        }
        if source.generation() > current.generation() {
            current.generation = source.generation();
        }
        return Ok(());
    }

    migrated.rules.push(SessionRule::new(
        source.id(),
        key,
        source.display_identity().clone(),
        source.decision(),
        source.generation(),
    ));
    Ok(())
}

/// Projects provenance-bearing schema-1 command rules into schema 2.
///
/// Schema-2 input is returned unchanged, so repeated migration is idempotent.
/// An allow rule keyed under a non-`none` sandbox backend is dropped, because
/// schema 2 no longer remembers which backend an allowance was scoped to.
///
/// # Errors
///
/// Returns [`MigrationError`] when the input state is invalid for its claimed
/// version or a command identity cannot be read.
pub fn migrate_v1_to_v2(state: SessionPermissions) -> Result<SessionPermissions, MigrationError> {
    if state.schema_version == SCHEMA_VERSION {
        validate_schema(&state, SCHEMA_VERSION)?;
        return Ok(state);
    }
    validate_schema(&state, LEGACY_SCHEMA_VERSION)?;

    let mut migrated = SessionPermissions {
        schema_version: SCHEMA_VERSION,
        next_generation: state.next_generation,
        rules: Vec::with_capacity(state.rules.len()),
    };

    for rule in state.rules {
        if rule.key().kind() != RuleKind::Command {
            migrated.rules.push(rule);
            continue;
        }
        let identity =
            parse_v1_command_identity(rule.key().canonical().as_bytes()).map_err(MigrationError::Identity)?;
        if rule.decision() == ConfirmedDecision::Allow && identity.backend != b"none" {
            continue;
        }
        let background =
            std::str::from_utf8(identity.background).map_err(|_| MigrationError::Identity(IdentityError::Empty))?;
        let command =
            std::str::from_utf8(identity.command).map_err(|_| MigrationError::Identity(IdentityError::Empty))?;
        let cwd = std::str::from_utf8(identity.cwd).map_err(|_| MigrationError::Identity(IdentityError::Empty))?;
        let target_os =
            std::str::from_utf8(identity.target_os).map_err(|_| MigrationError::Identity(IdentityError::Empty))?;
        let key = command_key_v2(command, cwd, background, target_os)?;
        merge_migration_candidate(&mut migrated, rule, key)?;
    }

    migrated.rules.sort_by_key(|rule| rule.id().get().get());
    validate_schema(&migrated, SCHEMA_VERSION)?;
    Ok(migrated)
}

#[cfg(test)]
mod tests;
