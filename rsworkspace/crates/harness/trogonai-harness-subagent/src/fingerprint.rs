//! Telling whether two asks are the same ask.
//!
//! An operation may be replayed: a crash mid-commit leaves a manager that has
//! to work out whether what it is about to do has already been done. A
//! fingerprint is how it works that out, so what goes into one is fixed and
//! length-prefixed rather than concatenated, and every enum contributes its
//! written spelling rather than its position.

use trogonai_harness_types::hash::{ContentHash, ContentHasher};

use crate::command::{Command, MessageCommand};
use crate::configuration::Configuration;
use crate::notification::NotificationPolicy;

mod constants;

use constants::{EFFECT_DOMAIN, REQUEST_DOMAIN};

/// What was asked for, before anything was done about it.
///
/// The referring ids are borrowed for the length of the call, because a
/// fingerprint is taken and the input thrown away.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OperationRequestFingerprintInput<'call> {
    /// What was asked.
    pub command: &'call Command,
    /// Who asked.
    pub actor_id: &'call str,
    /// Which child it is about.
    pub target_id: &'call str,
    /// Which session it came in through, where that is not the actor.
    pub source_id: Option<&'call str>,
    /// Whose child the target would end up being.
    pub effective_parent_id: Option<&'call str>,
}

impl<'call> OperationRequestFingerprintInput<'call> {
    /// `actor_id` asking `command` of `target_id`, with nothing else to say.
    #[must_use]
    pub const fn new(command: &'call Command, actor_id: &'call str, target_id: &'call str) -> Self {
        Self {
            command,
            actor_id,
            target_id,
            source_id: None,
            effective_parent_id: None,
        }
    }
}

/// What was asked for and what starting a child would set it up as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OperationFingerprintInput<'call> {
    /// What was asked for.
    pub request: OperationRequestFingerprintInput<'call>,
    /// What a child this operation starts would be set up as.
    pub bootstrap_configuration: Option<&'call Configuration>,
}

/// The identity of one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RequestFingerprint(ContentHash);

impl RequestFingerprint {
    /// The fingerprint of what was asked for.
    #[must_use]
    pub fn of(input: &OperationRequestFingerprintInput<'_>) -> Self {
        let mut hasher = ContentHasher::new();
        hasher.update(REQUEST_DOMAIN);
        hash_preamble(&mut hasher, input);
        hash_command(&mut hasher, input.command);
        Self(hasher.finish())
    }

    /// The fingerprint this request would have had before child permission
    /// modes were configurable.
    ///
    /// Only ever right for a create that did not name a permission mode, and
    /// only ever used to recognize an operation that was already committed back
    /// then. Anything else answers `None`.
    #[must_use]
    pub fn legacy_implicit_auto_create(input: &OperationRequestFingerprintInput<'_>) -> Option<Self> {
        let Command::Create(create) = input.command else {
            return None;
        };
        // Neither a chosen permission mode, a narrowed access nor isolation
        // existed back then, so a create carrying any cannot be one of those
        // operations.
        if create.permission_mode_explicit
            || !create.configuration.access.is_full()
            || !create.configuration.isolation.is_shared()
        {
            return None;
        }
        let mut hasher = ContentHasher::new();
        hasher.update(REQUEST_DOMAIN);
        hash_preamble(&mut hasher, input);
        hasher.update(b"create\0");
        hash_legacy_configuration(&mut hasher, &create.configuration);
        hash_string(&mut hasher, create.mode.label());
        hash_optional_string(&mut hasher, create.prompt.as_deref());
        Some(Self(hasher.finish()))
    }

    /// The fingerprint a stored digest names.
    ///
    /// Only for reading one back: a fingerprint built this way says nothing
    /// about what was asked until it is compared with one that was taken.
    #[must_use]
    pub const fn from_digest(digest: ContentHash) -> Self {
        Self(digest)
    }

    /// The fingerprint as a digest.
    #[must_use]
    pub const fn as_hash(self) -> ContentHash {
        self.0
    }
}

/// The identity of what one request turned into.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct OperationFingerprint(ContentHash);

impl OperationFingerprint {
    /// The fingerprint of what was done about a request.
    #[must_use]
    pub fn of(input: &OperationFingerprintInput<'_>) -> Self {
        Self::from_request(RequestFingerprint::of(&input.request), input.bootstrap_configuration)
    }

    /// The same, for a caller that already took the request's fingerprint.
    #[must_use]
    pub fn from_request(request: RequestFingerprint, bootstrap_configuration: Option<&Configuration>) -> Self {
        let mut hasher = ContentHasher::new();
        hasher.update(EFFECT_DOMAIN);
        hasher.update(request.as_hash().as_bytes());
        match bootstrap_configuration {
            Some(configuration) => {
                hasher.update(b"1");
                hash_configuration(&mut hasher, configuration);
            }
            None => hasher.update(b"0"),
        }
        Self(hasher.finish())
    }

    /// The fingerprint a stored digest names.
    ///
    /// Only for reading one back, as with
    /// [`RequestFingerprint::from_digest`].
    #[must_use]
    pub const fn from_digest(digest: ContentHash) -> Self {
        Self(digest)
    }

    /// The fingerprint as a digest.
    #[must_use]
    pub const fn as_hash(self) -> ContentHash {
        self.0
    }
}

/// Who asked, about whom, through where.
fn hash_preamble(hasher: &mut ContentHasher, input: &OperationRequestFingerprintInput<'_>) {
    hash_string(hasher, input.actor_id);
    hash_string(hasher, input.target_id);
    hash_optional_string(hasher, input.source_id);
    hash_optional_string(hasher, input.effective_parent_id);
}

/// What was asked.
fn hash_command(hasher: &mut ContentHasher, command: &Command) {
    match command {
        Command::Create(create) => {
            hasher.update(b"create\0");
            hash_configuration(hasher, &create.configuration);
            hash_string(hasher, create.mode.label());
            hash_optional_string(hasher, create.prompt.as_deref());
        }
        Command::Inspect(inspect) => {
            hasher.update(b"inspect\0");
            hash_string(hasher, inspect.id.as_str());
            hash_integer(hasher, inspect.sections.len() as u64);
            for section in &inspect.sections {
                hash_string(hasher, section.label());
            }
            hash_optional_string(hasher, inspect.cursor.map(|cursor| cursor.to_string()).as_deref());
            hash_integer(hasher, inspect.limit.get() as u64);
            match inspect.wait {
                Some(wait) => {
                    hasher.update(b"1");
                    hash_string(hasher, wait.until.label());
                    hash_optional_integer(hasher, wait.after_generation);
                    hash_integer(hasher, wait.timeout_ms);
                }
                None => hasher.update(b"0"),
            }
        }
        Command::Message(MessageCommand::Send { id, content }) => {
            hasher.update(b"message.send\0");
            hash_string(hasher, id.as_str());
            hash_string(hasher, content);
        }
        Command::Message(MessageCommand::Milestone { name }) => {
            hasher.update(b"message.milestone\0");
            hash_string(hasher, name.as_str());
        }
        Command::Relationship(relationship) => {
            hasher.update(b"relationship\0");
            hash_string(hasher, relationship.action.label());
            hash_string(hasher, relationship.id.as_str());
            hash_optional_string(
                hasher,
                relationship
                    .parent_id
                    .as_ref()
                    .map(trogonai_harness_types::SessionId::as_str),
            );
        }
        Command::Configure(configure) => {
            hasher.update(b"configure\0");
            hash_string(hasher, configure.id.as_str());
            hash_optional_string(hasher, configure.name.as_ref().map(crate::SubagentName::as_str));
            hash_optional_string(
                hasher,
                configure.model.as_ref().map(trogonai_harness_types::ModelId::as_str),
            );
            hash_optional_effort(hasher, configure.effort.as_ref());
            if let Some(permission_mode) = configure.permission_mode {
                hasher.update(b"permission_mode\0");
                hash_string(hasher, permission_mode.label());
            }
            match &configure.notifications {
                Some(notifications) => {
                    hasher.update(b"1");
                    hash_notifications(hasher, notifications);
                }
                None => hasher.update(b"0"),
            }
        }
        Command::Lifecycle(lifecycle) => {
            hasher.update(b"lifecycle\0");
            hash_string(hasher, lifecycle.id.as_str());
            hash_string(hasher, lifecycle.action.label());
        }
    }
}

/// What a child is set up to be.
fn hash_configuration(hasher: &mut ContentHasher, configuration: &Configuration) {
    hash_string(hasher, configuration.name.as_str());
    hash_optional_string(
        hasher,
        configuration
            .model
            .as_ref()
            .map(trogonai_harness_types::ModelId::as_str),
    );
    hash_optional_effort(hasher, configuration.effort.as_ref());
    hash_string(hasher, configuration.permission_mode.label());
    hash_notifications(hasher, &configuration.notifications);
    // Full access is left out so that every fingerprint taken before access
    // could be chosen still matches the same request taken now.
    if !configuration.access.is_full() {
        hasher.update(b"access\0");
        hash_string(hasher, configuration.access.label());
    }
    // Shared is left out for the same reason.
    if !configuration.isolation.is_shared() {
        hasher.update(b"isolation\0");
        hash_string(hasher, configuration.isolation.label());
    }
}

/// What a child is set up to be, as it was hashed before child permission
/// modes existed, which is to say with the permission mode left out.
fn hash_legacy_configuration(hasher: &mut ContentHasher, configuration: &Configuration) {
    hash_string(hasher, configuration.name.as_str());
    hash_optional_string(
        hasher,
        configuration
            .model
            .as_ref()
            .map(trogonai_harness_types::ModelId::as_str),
    );
    hash_optional_effort(hasher, configuration.effort.as_ref());
    hash_notifications(hasher, &configuration.notifications);
}

/// When a child is supposed to say something back.
fn hash_notifications(hasher: &mut ContentHasher, notifications: &NotificationPolicy) {
    hasher.update(flag(notifications.terminal.completed));
    hasher.update(flag(notifications.terminal.failed));
    hasher.update(flag(notifications.terminal.cancelled));
    hash_integer(hasher, notifications.milestones.len() as u64);
    for name in &notifications.milestones {
        hash_string(hasher, name.as_str());
    }
    hash_optional_integer(hasher, notifications.report_interval_ms);
    hash_optional_integer(hasher, notifications.report_duration_ms);
    hash_integer(hasher, notifications.stop_conditions.len() as u64);
    for condition in &notifications.stop_conditions {
        hash_string(hasher, condition.label());
    }
}

/// The one byte a yes or a no contributes.
const fn flag(value: bool) -> &'static [u8] {
    if value { b"1" } else { b"0" }
}

/// Text that may not be there.
fn hash_optional_string(hasher: &mut ContentHasher, value: Option<&str>) {
    match value {
        Some(text) => {
            hasher.update(b"1");
            hash_string(hasher, text);
        }
        None => hasher.update(b"0"),
    }
}

/// An effort that may not be there.
fn hash_optional_effort(hasher: &mut ContentHasher, value: Option<&trogonai_harness_types::config::ReasoningEffort>) {
    match value {
        Some(effort) => {
            hasher.update(b"1");
            hash_string(hasher, effort.label());
        }
        None => hasher.update(b"0"),
    }
}

/// A number that may not be there.
fn hash_optional_integer(hasher: &mut ContentHasher, value: Option<u64>) {
    match value {
        Some(number) => {
            hasher.update(b"1");
            hash_integer(hasher, number);
        }
        None => hasher.update(b"0"),
    }
}

/// Text, with its length first so two fields cannot run together.
fn hash_string(hasher: &mut ContentHasher, value: &str) {
    hash_integer(hasher, value.len() as u64);
    hasher.update(value.as_bytes());
}

/// A number, always eight bytes and always the same way round.
fn hash_integer(hasher: &mut ContentHasher, value: u64) {
    hasher.update(&value.to_le_bytes());
}

#[cfg(test)]
mod tests;
