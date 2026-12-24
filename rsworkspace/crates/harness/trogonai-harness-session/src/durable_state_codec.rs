//! How a whole session is written down and read back.
//!
//! The record is written as text rather than assembled as a tree, because a
//! session file is compared against a digest of exactly the bytes that were
//! written.

use std::fmt::Write as _;
use std::num::NonZeroU64;

use serde_json::{Map, Value};
use trogonai_harness_permissions::session_state::{
    ConfirmedDecision, DisplayIdentity, LEGACY_SCHEMA_VERSION, RuleId, RuleIdentity, RuleKey, RuleKind, SCHEMA_VERSION,
    SessionPermissions, SessionRule, migrate_v1_to_v2, validate_schema,
};
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ModelId, ModelRecoveryAction, ModelRecoveryCause, ProviderId, SessionId, WorkId};

use crate::durable::{DurableBytes, exact_object, parse_conversation_language, validate_workspace_root};
use crate::durable_state::{
    DecodeLimits, DurableHistory, DurableSessionPreferences, DurableSessionState, EncodeSummary, ProviderAttempts,
    RecoveryCheckpoint, RecoveryCheckpointDisposition, RecoveryToolState,
};
use crate::durable_turn::{
    durable_execution_json, durable_turn_json, durable_user_turn_json, parse_durable_execution, parse_durable_turn,
    parse_durable_user_turn,
};
use crate::layout::WorkspaceRoot;
use crate::session_metadata::{MAX_PERMISSION_STATE_BYTES, MAX_RECOVERY_CHECKPOINT_BYTES, SessionMetadataError};
use crate::stored_session::{SessionFormatError, require_bool, require_str};
use crate::turn_authority::{TurnAuthority, checkpoint_turn_authority_json, parse_turn_authority};

/// Writes a session down, and says what was written.
///
/// The summary measures only what this call appended, so a caller that writes
/// into a buffer it already owns still gets the digest of the record alone.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] when the session contradicts
/// itself, which is [`DurableSessionState::validate`].
pub fn encode_state(out: &mut String, state: &DurableSessionState) -> Result<EncodeSummary, SessionFormatError> {
    state.validate()?;
    let start = out.len();

    out.push_str("{\"id\":");
    push_json_string(out, state.id.as_str());
    out.push_str(",\"origin_workspace_root\":");
    push_json_string(out, state.origin_workspace_root.as_str());
    out.push_str(",\"workspace_root\":");
    push_json_string(out, state.workspace_root.as_str());
    let _ = write!(
        out,
        ",\"created_at_ms\":{},\"updated_at_ms\":{}",
        state.created_at.as_millis(),
        state.updated_at.as_millis()
    );
    out.push_str(",\"conversation_language\":");
    push_json_string(out, state.conversation_language.as_str());
    out.push_str(",\"preferences\":");
    push_preferences(out, &state.preferences);
    out.push_str(",\"history\":[");
    for (index, turn) in state.history.turns().iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        push_value(out, &durable_turn_json(turn));
    }
    let _ = write!(
        out,
        "],\"total_input_tokens\":{},\"total_output_tokens\":{},\"context_history_start\":{}",
        state.total_input_tokens,
        state.total_output_tokens,
        state.history.context_start()
    );
    out.push_str(",\"permission_state\":");
    push_value(out, &permission_state_json(&state.permission_state));
    if let Some(work_id) = &state.last_subagent_work_id {
        out.push_str(",\"last_subagent_work_id\":");
        push_json_string(out, work_id.as_str());
    }
    if state.subagent_child {
        out.push_str(",\"subagent_child\":true");
    }
    if let Some(checkpoint) = &state.recovery_checkpoint {
        out.push_str(",\"recovery_checkpoint\":");
        push_value(out, &recovery_checkpoint_json(checkpoint));
    }
    if !state.reply_usage.is_empty() {
        out.push_str(",\"reply_usage\":");
        push_value(out, &state.reply_usage.json());
    }
    if !state.task_contract.is_empty() {
        out.push_str(",\"task_contract\":");
        push_value(out, &state.task_contract.json());
    }
    if !state.adopted_transcript.is_empty() {
        out.push_str(",\"adopted_transcript\":");
        push_value(out, &state.adopted_transcript.json());
    }
    out.push('}');

    Ok(EncodeSummary::of(&out.as_bytes()[start..]))
}

/// Reads a session back from what was written down.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] for anything that is not a record
/// this writes: a key out of turn, a key nobody here knows, a field that is not
/// what it should be, more turns than `limits` allows, or a session that
/// contradicts itself.
pub fn decode_state(source: &str, limits: DecodeLimits) -> Result<DurableSessionState, SessionFormatError> {
    decode_state_impl(source, limits, false)
}

/// Reads an old persisted state without requiring modern cache-token totals.
///
/// Permission schema 1 is accepted on read without migration. Every other rule
/// is unchanged.
///
/// # Errors
///
/// Same as [`decode_state`].
pub fn decode_legacy_state(source: &str, limits: DecodeLimits) -> Result<DurableSessionState, SessionFormatError> {
    decode_state_impl(source, limits, true)
}

fn decode_state_impl(
    source: &str,
    limits: DecodeLimits,
    legacy_contract: bool,
) -> Result<DurableSessionState, SessionFormatError> {
    if source.len() > limits.max_value_bytes {
        return Err(SessionFormatError::Malformed);
    }
    let document = crate::canonical_checkpoint::strict_json(source).map_err(|_| SessionFormatError::Malformed)?;
    let object = document.as_object().ok_or(SessionFormatError::Malformed)?;
    let mut fields = OrderedFields::new(object);

    let id = SessionId::new(text(fields.expect("id")?)?).map_err(|_| SessionFormatError::Malformed)?;
    let origin_workspace_root = workspace_root(fields.expect("origin_workspace_root")?)?;
    let workspace_root = workspace_root(fields.expect("workspace_root")?)?;
    let created_at = UnixMillis::new(integer(fields.expect("created_at_ms")?)?);
    let updated_at = UnixMillis::new(integer(fields.expect("updated_at_ms")?)?);
    let conversation_language = parse_conversation_language(text(fields.expect("conversation_language")?)?)?;
    let preferences = parse_preferences(fields.expect("preferences")?)?;

    let turns_value = fields.expect("history")?;
    let stored_turns = turns_value.as_array().ok_or(SessionFormatError::Malformed)?;
    if stored_turns.len() > limits.max_history_turns {
        return Err(SessionFormatError::Malformed);
    }
    let turns = stored_turns
        .iter()
        .map(parse_durable_turn)
        .collect::<Result<Vec<HistoryTurn>, SessionFormatError>>()?;

    let total_input_tokens = counted(fields.expect("total_input_tokens")?)?;
    let total_output_tokens = counted(fields.expect("total_output_tokens")?)?;

    let context_start = match fields.take("context_history_start") {
        Some(value) => usize::try_from(counted(value)?).map_err(|_| SessionFormatError::Malformed)?,
        None => 0,
    };
    let permission_state = match fields.take("permission_state") {
        Some(value) => {
            if legacy_contract {
                parse_stored_permission_state(value)?
            } else {
                parse_permission_state(value)?
            }
        }
        None => SessionPermissions::new(),
    };
    let _ = fields.take("usage");
    let last_subagent_work_id = match fields.take("last_subagent_work_id") {
        Some(value) => Some(WorkId::new(text(value)?).map_err(|_| SessionFormatError::Malformed)?),
        None => None,
    };
    let subagent_child = match fields.take("subagent_child") {
        Some(Value::Bool(true)) => true,
        Some(_) => return Err(SessionFormatError::Malformed),
        None => false,
    };
    let recovery_checkpoint = match fields.take("recovery_checkpoint") {
        Some(value) => Some(parse_recovery_checkpoint(value)?),
        None => None,
    };
    let reply_usage = match fields.take("reply_usage") {
        Some(value) => crate::reply_usage::ReplyUsageState::parse(value).ok_or(SessionFormatError::Malformed)?,
        None => Default::default(),
    };
    let task_contract = match fields.take("task_contract") {
        Some(value) => crate::task_contract::TaskContractState::parse(value).ok_or(SessionFormatError::Malformed)?,
        None => Default::default(),
    };
    let adopted_transcript = match fields.take("adopted_transcript") {
        Some(value) => {
            crate::adopted_transcript::AdoptedTranscriptState::parse(value).ok_or(SessionFormatError::Malformed)?
        }
        None => Default::default(),
    };
    fields.end()?;

    let state = DurableSessionState {
        component_images: Default::default(),
        id,
        origin_workspace_root,
        workspace_root,
        created_at,
        updated_at,
        conversation_language,
        preferences,
        history: DurableHistory::restored(turns, context_start).ok_or(SessionFormatError::Malformed)?,
        total_input_tokens,
        total_output_tokens,
        reply_usage,
        task_contract,
        adopted_transcript,
        permission_state,
        last_subagent_work_id,
        subagent_child,
        recovery_checkpoint,
    };
    if legacy_contract {
        state.validate_legacy()?;
    } else {
        state.validate()?;
    }
    Ok(state)
}

/// How the rules a person confirmed are written down.
#[must_use]
pub fn permission_state_json(state: &SessionPermissions) -> Value {
    let mut record = Map::new();
    record.insert("schema_version".to_owned(), Value::from(u64::from(SCHEMA_VERSION)));
    record.insert("next_generation".to_owned(), Value::from(state.next_generation().get()));
    let rules = state
        .rules()
        .iter()
        .map(|rule| {
            let mut stored = Map::new();
            stored.insert("id".to_owned(), Value::from(rule.id().get().get()));
            stored.insert("kind".to_owned(), Value::String(rule.key().kind().label().to_owned()));
            stored.insert(
                "canonical".to_owned(),
                DurableBytes::new(rule.key().canonical().as_bytes()).to_json(),
            );
            stored.insert(
                "display_identity".to_owned(),
                DurableBytes::new(rule.display_identity().as_bytes()).to_json(),
            );
            stored.insert("decision".to_owned(), Value::String(rule.decision().label().to_owned()));
            stored.insert("generation".to_owned(), Value::from(rule.generation().get()));
            Value::Object(stored)
        })
        .collect();
    record.insert("rules".to_owned(), Value::Array(rules));
    Value::Object(record)
}

/// Reads back the rules a person confirmed, under the schema version stored.
///
/// Schema 1 is accepted on read so a caller can migrate or validate it
/// separately. [`parse_permission_state`] is what most callers want: it returns
/// schema 2, migrating provenance-bearing command rules on the way in.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] for a record written under a
/// schema no runtime wrote, a rule that is not one, or a set of rules that could not
/// have come from one session.
pub fn parse_stored_permission_state(value: &Value) -> Result<SessionPermissions, SessionFormatError> {
    let object = exact_object(value, &["schema_version", "next_generation", "rules"])?;
    let schema_version =
        u8::try_from(require_u64(object, "schema_version")?).map_err(|_| SessionFormatError::Malformed)?;
    if schema_version != LEGACY_SCHEMA_VERSION && schema_version != SCHEMA_VERSION {
        return Err(SessionFormatError::Malformed);
    }
    let next_generation = require_nonzero(object, "next_generation")?;
    let stored_rules = object
        .get("rules")
        .and_then(Value::as_array)
        .ok_or(SessionFormatError::Malformed)?;

    let mut rules = Vec::with_capacity(stored_rules.len());
    for stored in stored_rules {
        let rule = exact_object(
            stored,
            &["id", "kind", "canonical", "display_identity", "decision", "generation"],
        )?;
        let kind = RuleKind::parse(require_str(rule, "kind")?).ok_or(SessionFormatError::Malformed)?;
        let canonical = RuleIdentity::new(DurableBytes::required_from_object(rule, "canonical")?.into_bytes())
            .map_err(|_| SessionFormatError::Malformed)?;
        let display_identity =
            DisplayIdentity::new(DurableBytes::required_from_object(rule, "display_identity")?.into_bytes())
                .map_err(|_| SessionFormatError::Malformed)?;
        let decision = ConfirmedDecision::parse(require_str(rule, "decision")?).ok_or(SessionFormatError::Malformed)?;
        rules.push(SessionRule::new(
            RuleId::new(require_nonzero(rule, "id")?),
            RuleKey::new(kind, canonical),
            display_identity,
            decision,
            require_nonzero(rule, "generation")?,
        ));
    }

    let state = SessionPermissions::from_rules_with_version(schema_version, next_generation, rules)
        .map_err(|_| SessionFormatError::Malformed)?;
    validate_schema(&state, schema_version).map_err(|_| SessionFormatError::Malformed)?;
    Ok(state)
}

/// Reads back the rules a person confirmed.
///
/// A record still on schema 1 is projected into schema 2 before it is handed
/// back, because every writer and every resume path in this runtime speaks schema 2.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] for a record written under a
/// schema no runtime wrote, a rule that is not one, a set of rules that could not
/// have come from one session, or a schema-1 state that cannot be migrated.
pub fn parse_permission_state(value: &Value) -> Result<SessionPermissions, SessionFormatError> {
    let stored = parse_stored_permission_state(value)?;
    if stored.schema_version() == LEGACY_SCHEMA_VERSION {
        migrate_v1_to_v2(stored).map_err(|_| SessionFormatError::Malformed)
    } else {
        Ok(stored)
    }
}

/// How a cut-off turn is written down.
#[must_use]
pub fn recovery_checkpoint_json(checkpoint: &RecoveryCheckpoint) -> Value {
    let mut record = Map::new();
    if checkpoint.disposition == RecoveryCheckpointDisposition::HistoryOnly {
        record.insert("disposition".to_owned(), Value::String("history_only".to_owned()));
    }
    record.insert(
        "version".to_owned(),
        Value::from(crate::format_requirement::FormatRequirement::checkpoint(checkpoint).recovery_schema()),
    );
    record.insert("turn_id".to_owned(), Value::from(checkpoint.turn_id.get()));
    record.insert("user".to_owned(), durable_user_turn_json(&checkpoint.user));
    record.insert("assistant_source".to_owned(), checkpoint.assistant_source.to_json());
    record.insert("execution".to_owned(), durable_execution_json(&checkpoint.execution));
    record.insert(
        "cause".to_owned(),
        Value::String(cause_label(checkpoint.cause).to_owned()),
    );
    record.insert(
        "action".to_owned(),
        Value::String(action_label(checkpoint.action).to_owned()),
    );
    record.insert(
        "tool_state".to_owned(),
        Value::String(checkpoint.tool_state.label().to_owned()),
    );
    record.insert(
        "authority".to_owned(),
        checkpoint_turn_authority_json(&checkpoint.authority),
    );
    record.insert(
        "requested_fast_mode".to_owned(),
        Value::Bool(checkpoint.requested_fast_mode),
    );
    record.insert("fast_mode".to_owned(), Value::Bool(checkpoint.fast_mode));
    record.insert(
        "max_provider_attempts".to_owned(),
        Value::from(checkpoint.attempts.max().get()),
    );
    record.insert(
        "consumed_provider_attempts".to_owned(),
        Value::from(checkpoint.attempts.consumed()),
    );
    record.insert(
        "outstanding_reservation".to_owned(),
        Value::Bool(checkpoint.attempts.outstanding_reservation()),
    );
    Value::Object(record)
}

/// Reads back a cut-off turn.
///
/// # Errors
///
/// Returns [`SessionFormatError::Malformed`] for a checkpoint written under
/// another version, one that names a turn nothing could have been, one whose
/// route model could not be sent as it is spelled, or one whose provider budget
/// contradicts itself.
pub fn parse_recovery_checkpoint(value: &Value) -> Result<RecoveryCheckpoint, SessionFormatError> {
    let raw_object = value.as_object().ok_or(SessionFormatError::Malformed)?;
    let version = require_u64(raw_object, "version")?;
    let legacy_route = raw_object.contains_key("route_identity");
    let object = if legacy_route {
        validate_legacy_recovery_route(at(raw_object, "route_identity")?, version)?;
        let delivery = require_str(raw_object, "delivery")?;
        if delivery != "possibly_sent" && delivery != "definitely_unsent" {
            return Err(SessionFormatError::Malformed);
        }
        exact_object(
            value,
            &[
                "version",
                "route_identity",
                "delivery",
                "turn_id",
                "user",
                "assistant_source",
                "execution",
                "cause",
                "action",
                "tool_state",
                "route_model",
                "requested_fast_mode",
                "fast_mode",
                "max_provider_attempts",
                "consumed_provider_attempts",
                "outstanding_reservation",
            ],
        )?
    } else {
        match version {
            1 if raw_object.contains_key("route_provider") => exact_object(
                value,
                &[
                    "version",
                    "turn_id",
                    "user",
                    "assistant_source",
                    "execution",
                    "cause",
                    "action",
                    "tool_state",
                    "route_model",
                    "route_provider",
                    "requested_fast_mode",
                    "fast_mode",
                    "max_provider_attempts",
                    "consumed_provider_attempts",
                    "outstanding_reservation",
                ],
            )?,
            1 => exact_object(
                value,
                &[
                    "version",
                    "turn_id",
                    "user",
                    "assistant_source",
                    "execution",
                    "cause",
                    "action",
                    "tool_state",
                    "route_model",
                    "requested_fast_mode",
                    "fast_mode",
                    "max_provider_attempts",
                    "consumed_provider_attempts",
                    "outstanding_reservation",
                ],
            )?,
            2..=5 => {
                let mut fields = vec![
                    "version",
                    "turn_id",
                    "user",
                    "assistant_source",
                    "execution",
                    "cause",
                    "action",
                    "tool_state",
                    "authority",
                    "requested_fast_mode",
                    "fast_mode",
                    "max_provider_attempts",
                    "consumed_provider_attempts",
                    "outstanding_reservation",
                ];
                if version >= 3 && raw_object.contains_key("disposition") {
                    fields.push("disposition");
                }
                exact_object(value, &fields)?
            }
            _ => return Err(SessionFormatError::Malformed),
        }
    };

    let authority = if legacy_route || version == 1 {
        let model = DurableBytes::required_from_object(object, "route_model")?;
        let provider = if legacy_route || !object.contains_key("route_provider") {
            ProviderId::Gateway
        } else {
            ProviderId::parse(require_str(object, "route_provider")?).ok_or(SessionFormatError::Malformed)?
        };
        TurnAuthority::new(
            provider,
            ModelId::new(model.as_str().ok_or(SessionFormatError::Malformed)?)
                .map_err(|_| SessionFormatError::Malformed)?,
        )
    } else {
        if version >= 3 {
            crate::turn_authority::parse_checkpoint_turn_authority(at(object, "authority")?)?
        } else {
            parse_turn_authority(at(object, "authority")?)?
        }
    };

    let max = require_u64(object, "max_provider_attempts")?;
    let max = usize::try_from(max).map_err(|_| SessionFormatError::Malformed)?;
    let max = std::num::NonZeroUsize::new(max).ok_or(SessionFormatError::Malformed)?;
    let consumed = usize::try_from(require_u64(object, "consumed_provider_attempts")?)
        .map_err(|_| SessionFormatError::Malformed)?;
    let attempts = ProviderAttempts::restored(max, consumed, require_bool(object, "outstanding_reservation")?)
        .ok_or(SessionFormatError::Malformed)?;

    let checkpoint = RecoveryCheckpoint {
        disposition: if legacy_route || object.get("disposition").is_some_and(|value| value == "history_only") {
            RecoveryCheckpointDisposition::HistoryOnly
        } else {
            RecoveryCheckpointDisposition::Continuable
        },
        turn_id: require_nonzero(object, "turn_id")?,
        user: parse_durable_user_turn(at(object, "user")?)?,
        assistant_source: DurableBytes::required_from_object(object, "assistant_source")?,
        execution: parse_durable_execution(at(object, "execution")?)?,
        cause: parse_cause(require_str(object, "cause")?)?,
        action: parse_action(require_str(object, "action")?)?,
        tool_state: RecoveryToolState::parse(require_str(object, "tool_state")?)
            .ok_or(SessionFormatError::Malformed)?,
        authority,
        requested_fast_mode: require_bool(object, "requested_fast_mode")?,
        fast_mode: require_bool(object, "fast_mode")?,
        attempts,
    };
    if object.contains_key("disposition") && require_str(object, "disposition")? != "history_only" {
        return Err(SessionFormatError::Malformed);
    }
    let requirement = if legacy_route {
        crate::format_requirement::FormatRequirement::execution(&checkpoint.execution)
    } else {
        crate::format_requirement::FormatRequirement::checkpoint(&checkpoint)
    };
    if requirement != crate::format_requirement::FormatRequirement::Base && version < requirement.recovery_schema() {
        return Err(SessionFormatError::Malformed);
    }
    Ok(checkpoint)
}

fn validate_legacy_recovery_route(value: &Value, version: u64) -> Result<(), SessionFormatError> {
    let object = match version {
        2 => exact_object(value, &["connection_id", "adapter_kind", "permission_review_model_id"])?,
        3 => exact_object(
            value,
            &[
                "connection_id",
                "adapter_kind",
                "permission_review_model_id",
                "vision_model_id",
                "subagent_model_id",
            ],
        )?,
        4 => exact_object(
            value,
            &[
                "version",
                "connection_id",
                "adapter_kind",
                "endpoint",
                "protocol",
                "credential_ref",
                "permission_review_model_id",
                "vision_model_id",
                "subagent_model_id",
            ],
        )?,
        _ => return Err(SessionFormatError::Malformed),
    };
    if require_str(object, "connection_id")? != "vercel" || require_str(object, "adapter_kind")? != "vercel_ai_gateway"
    {
        return Err(SessionFormatError::Malformed);
    }
    if version == 4 && (require_u64(object, "version")? != 1 || require_str(object, "protocol")? != "vercel_ai_gateway")
    {
        return Err(SessionFormatError::Malformed);
    }
    for (key, field) in object.iter() {
        if key == "version" {
            continue;
        }
        let Value::String(text) = field else {
            return Err(SessionFormatError::Malformed);
        };
        if text.len() > 4096 || !text.is_ascii() {
            return Err(SessionFormatError::Malformed);
        }
    }
    Ok(())
}

/// The keys of one object, read in the order they were written.
struct OrderedFields<'value> {
    entries: std::iter::Peekable<serde_json::map::Iter<'value>>,
}

impl<'value> OrderedFields<'value> {
    fn new(object: &'value Map<String, Value>) -> Self {
        Self {
            entries: object.iter().peekable(),
        }
    }

    fn expect(&mut self, key: &str) -> Result<&'value Value, SessionFormatError> {
        match self.entries.next() {
            Some((name, value)) if name == key => Ok(value),
            _ => Err(SessionFormatError::Malformed),
        }
    }

    fn take(&mut self, key: &str) -> Option<&'value Value> {
        if self.entries.peek().is_some_and(|(name, _)| name.as_str() == key) {
            return self.entries.next().map(|(_, value)| value);
        }
        None
    }

    fn end(&mut self) -> Result<(), SessionFormatError> {
        match self.entries.next() {
            None => Ok(()),
            Some(_) => Err(SessionFormatError::Malformed),
        }
    }
}

/// Reads persisted preferences back, including the legacy spellings still on
/// disk from older runtime versions.
///
/// # Errors
pub fn parse_preferences(value: &Value) -> Result<DurableSessionPreferences, SessionFormatError> {
    let object = value.as_object().ok_or(SessionFormatError::Malformed)?;
    let legacy = object.contains_key("connection_id") || object.contains_key("model_id");
    let mut permitted = value.clone();
    permitted
        .as_object_mut()
        .ok_or(SessionFormatError::Malformed)?
        .remove("ultrafast_mode");
    let object = if legacy {
        exact_object(&permitted, &["connection_id", "model_id", "effort", "fast_mode"])?
    } else if object.contains_key("provider") {
        exact_object(&permitted, &["provider", "model", "effort", "fast_mode"])?
    } else {
        exact_object(&permitted, &["model", "effort", "fast_mode"])?
    };
    if legacy && require_str(object, "connection_id")? != "vercel" {
        return Err(SessionFormatError::Malformed);
    }
    let provider = match object.get("provider") {
        Some(saved) => Some(Box::new(
            trogonai_harness_types::provider::parse_saved(saved).map_err(|_| SessionFormatError::Malformed)?,
        )),
        None => None,
    };
    let model_key = if legacy { "model_id" } else { "model" };
    let model = ModelId::new(require_str(object, model_key)?).map_err(|_| SessionFormatError::Malformed)?;
    crate::durable::validate_model(model.as_str())?;
    let effort = require_str(object, "effort")?
        .parse::<ReasoningEffort>()
        .map_err(|_| SessionFormatError::Malformed)?;
    let fast_mode = require_bool(object, "fast_mode")?;
    Ok(DurableSessionPreferences {
        service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::from_enabled(
            match value.get("ultrafast_mode") {
                Some(value) => value.as_bool().ok_or(SessionFormatError::Malformed)?,
                None => false,
            },
        ),
        model,
        effort,
        fast_mode,
        provider,
    })
}

/// Writes a `preferences` object, the one spelling every session format
/// that holds one shares.
///
/// The provider is written only when the session records one, and only one
/// with a durable identity: a configured provider that was never bound to its
/// definition cannot be told apart on the way back.
pub(crate) fn push_preferences(out: &mut String, preferences: &DurableSessionPreferences) {
    out.push_str("{\"model\":");
    push_json_string(out, preferences.model.as_str());
    out.push_str(",\"effort\":");
    push_json_string(out, preferences.effort.label());
    out.push_str(",\"fast_mode\":");
    out.push_str(if preferences.fast_mode { "true" } else { "false" });
    if preferences.service_tier.enabled() {
        out.push_str(",\"ultrafast_mode\":true");
    }
    if let Some(provider) = preferences.provider.as_deref()
        && let Ok(saved) = serde_json::to_string(provider)
    {
        out.push_str(",\"provider\":");
        out.push_str(&saved);
    }
    out.push('}');
}

/// Writes permission state down as the bytes beside a log.
///
/// # Errors
///
/// Returns [`SessionMetadataError::TooLarge`] when the encoded record exceeds
/// [`MAX_PERMISSION_STATE_BYTES`], and [`SessionMetadataError::Invalid`] when
/// the state could not be encoded.
pub fn encode_permission_state(state: &SessionPermissions) -> Result<String, SessionMetadataError> {
    let encoded = serde_json::to_string(&permission_state_json(state)).map_err(|_| SessionMetadataError::Invalid)?;
    if encoded.is_empty() || encoded.len() > MAX_PERMISSION_STATE_BYTES {
        return Err(SessionMetadataError::TooLarge);
    }
    Ok(encoded)
}

/// Reads permission state back from the bytes beside a log.
///
/// # Errors
///
/// Returns [`SessionMetadataError::TooLarge`] when `bytes` exceeds
/// [`MAX_PERMISSION_STATE_BYTES`], and [`SessionMetadataError::Invalid`] when
/// the record is not one this runtime wrote.
pub fn decode_permission_state(bytes: &str) -> Result<SessionPermissions, SessionMetadataError> {
    if bytes.is_empty() || bytes.len() > MAX_PERMISSION_STATE_BYTES {
        return Err(SessionMetadataError::TooLarge);
    }
    let value: Value = serde_json::from_str(bytes).map_err(|_| SessionMetadataError::Invalid)?;
    parse_permission_state(&value).map_err(|_| SessionMetadataError::Invalid)
}

/// Writes a recovery checkpoint down as the bytes beside a log.
///
/// # Errors
///
/// Returns [`SessionMetadataError::TooLarge`] when the encoded record exceeds
/// [`MAX_RECOVERY_CHECKPOINT_BYTES`], and [`SessionMetadataError::Invalid`]
/// when the checkpoint could not be encoded.
pub fn encode_recovery_checkpoint(checkpoint: &RecoveryCheckpoint) -> Result<String, SessionMetadataError> {
    let encoded = bounded_json(&recovery_checkpoint_json(checkpoint), MAX_RECOVERY_CHECKPOINT_BYTES)?;
    if encoded.is_empty() || encoded.len() > MAX_RECOVERY_CHECKPOINT_BYTES {
        return Err(SessionMetadataError::TooLarge);
    }
    Ok(encoded)
}

pub(crate) fn bounded_json(value: &Value, cap: usize) -> Result<String, SessionMetadataError> {
    struct Counter {
        bytes: usize,
        cap: usize,
    }
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let next = self
                .bytes
                .checked_add(bytes.len())
                .filter(|next| *next <= self.cap)
                .ok_or_else(|| std::io::Error::other("encoded record exceeds its budget"))?;
            self.bytes = next;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Counter { bytes: 0, cap };
    serde_json::to_writer(&mut count, value).map_err(|_| SessionMetadataError::TooLarge)?;
    let mut bytes = Vec::with_capacity(count.bytes);
    serde_json::to_writer(&mut bytes, value).map_err(|_| SessionMetadataError::Invalid)?;
    String::from_utf8(bytes).map_err(|_| SessionMetadataError::Invalid)
}

/// Reads a recovery checkpoint back from the bytes beside a log.
///
/// # Errors
///
/// Returns [`SessionMetadataError::TooLarge`] when `bytes` exceeds
/// [`MAX_RECOVERY_CHECKPOINT_BYTES`], and [`SessionMetadataError::Invalid`]
/// when the record is not one this runtime wrote.
pub fn decode_recovery_checkpoint(bytes: &str) -> Result<RecoveryCheckpoint, SessionMetadataError> {
    if bytes.is_empty() || bytes.len() > MAX_RECOVERY_CHECKPOINT_BYTES {
        return Err(SessionMetadataError::TooLarge);
    }
    let value = crate::canonical_checkpoint::strict_json(bytes).map_err(|_| SessionMetadataError::Invalid)?;
    parse_recovery_checkpoint(&value).map_err(|_| SessionMetadataError::Invalid)
}

fn workspace_root(value: &Value) -> Result<WorkspaceRoot, SessionFormatError> {
    let raw = text(value)?;
    validate_workspace_root(raw)?;
    WorkspaceRoot::new(raw).ok_or(SessionFormatError::Malformed)
}

fn at<'value>(object: &'value Map<String, Value>, key: &str) -> Result<&'value Value, SessionFormatError> {
    object.get(key).ok_or(SessionFormatError::Malformed)
}

fn text(value: &Value) -> Result<&str, SessionFormatError> {
    value.as_str().ok_or(SessionFormatError::Malformed)
}

fn integer(value: &Value) -> Result<i64, SessionFormatError> {
    value.as_i64().ok_or(SessionFormatError::Malformed)
}

fn counted(value: &Value) -> Result<u64, SessionFormatError> {
    value.as_u64().ok_or(SessionFormatError::Malformed)
}

#[expect(dead_code, reason = "scalar decoder retained for durable format parity")]
fn flag(value: &Value) -> Result<bool, SessionFormatError> {
    value.as_bool().ok_or(SessionFormatError::Malformed)
}

fn require_u64(object: &Map<String, Value>, key: &str) -> Result<u64, SessionFormatError> {
    counted(at(object, key)?)
}

fn require_nonzero(object: &Map<String, Value>, key: &str) -> Result<NonZeroU64, SessionFormatError> {
    NonZeroU64::new(require_u64(object, key)?).ok_or(SessionFormatError::Malformed)
}

fn push_json_string(out: &mut String, value: &str) {
    push_value(out, &Value::String(value.to_owned()));
}

fn push_value(out: &mut String, value: &Value) {
    out.push_str(&value.to_string());
}

fn cause_label(cause: ModelRecoveryCause) -> &'static str {
    match cause {
        ModelRecoveryCause::NetworkInterrupted => "network_interrupted",
        ModelRecoveryCause::ConnectivityLost => "connectivity_lost",
        ModelRecoveryCause::ResponseInterrupted => "response_interrupted",
        ModelRecoveryCause::ResponseMalformed => "response_malformed",
        ModelRecoveryCause::ProviderStreamTimeout => "provider_stream_timeout",
        ModelRecoveryCause::ProviderUnavailable => "provider_unavailable",
        ModelRecoveryCause::RateLimited => "rate_limited",
        ModelRecoveryCause::SystemResumed => "system_resumed",
        ModelRecoveryCause::Authentication => "authentication",
        ModelRecoveryCause::RequestLimitReached => "request_limit_reached",
        ModelRecoveryCause::CompactionPrepared => "compaction_prepared",
    }
}

fn parse_cause(raw: &str) -> Result<ModelRecoveryCause, SessionFormatError> {
    match raw {
        "network_interrupted" => Ok(ModelRecoveryCause::NetworkInterrupted),
        "connectivity_lost" => Ok(ModelRecoveryCause::ConnectivityLost),
        "response_interrupted" => Ok(ModelRecoveryCause::ResponseInterrupted),
        "response_malformed" => Ok(ModelRecoveryCause::ResponseMalformed),
        "provider_stream_timeout" => Ok(ModelRecoveryCause::ProviderStreamTimeout),
        "provider_unavailable" => Ok(ModelRecoveryCause::ProviderUnavailable),
        "rate_limited" => Ok(ModelRecoveryCause::RateLimited),
        "system_resumed" => Ok(ModelRecoveryCause::SystemResumed),
        "authentication" => Ok(ModelRecoveryCause::Authentication),
        "request_limit_reached" => Ok(ModelRecoveryCause::RequestLimitReached),
        "compaction_prepared" => Ok(ModelRecoveryCause::CompactionPrepared),
        _ => Err(SessionFormatError::Malformed),
    }
}

fn action_label(action: ModelRecoveryAction) -> &'static str {
    match action {
        ModelRecoveryAction::RetryingRequest => "retrying_request",
        ModelRecoveryAction::ContinuingResponse => "continuing_response",
        ModelRecoveryAction::RegeneratingTool => "regenerating_tool",
        ModelRecoveryAction::ContinuingAfterTool => "continuing_after_tool",
        ModelRecoveryAction::DeliveringResponse => "delivering_response",
        ModelRecoveryAction::ReconcilingTool => "reconciling_tool",
        ModelRecoveryAction::WaitingForConnectivity => "waiting_for_connectivity",
        ModelRecoveryAction::CheckingLiveness => "checking_liveness",
        ModelRecoveryAction::Paused => "paused",
    }
}

fn parse_action(raw: &str) -> Result<ModelRecoveryAction, SessionFormatError> {
    match raw {
        "retrying_request" => Ok(ModelRecoveryAction::RetryingRequest),
        "continuing_response" => Ok(ModelRecoveryAction::ContinuingResponse),
        "regenerating_tool" => Ok(ModelRecoveryAction::RegeneratingTool),
        "continuing_after_tool" => Ok(ModelRecoveryAction::ContinuingAfterTool),
        "delivering_response" => Ok(ModelRecoveryAction::DeliveringResponse),
        "reconciling_tool" => Ok(ModelRecoveryAction::ReconcilingTool),
        "waiting_for_connectivity" => Ok(ModelRecoveryAction::WaitingForConnectivity),
        "checking_liveness" => Ok(ModelRecoveryAction::CheckingLiveness),
        "paused" => Ok(ModelRecoveryAction::Paused),
        _ => Err(SessionFormatError::Malformed),
    }
}

#[cfg(test)]
#[path = "durable_state_codec_tests.rs"]
mod tests;
