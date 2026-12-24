//! The tool a model manages child sessions through.
//!
//! Everything here is reading arguments. What a command means and whether it is
//! one at all is `trogonai-harness-subagent`'s, and carrying it out belongs to whatever is
//! managing children, which is a later phase and reaches this file as
//! [`SubagentProvider`]. So this is two passes and no more: JSON into the input
//! shape, refusing a field nobody described and a value of the wrong type, and
//! then the domain's own check.

use crate::tool_schema::shipped_name;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Map, Value};
use trogonai_harness_contracts::schema::{Fields, JsonType, ObjectSchema, Property, PropertyValue};
use trogonai_harness_contracts::{
    CallPresentation, LabelArgKind, PermissionMode, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome,
    ToolRisk, ToolSpec,
};
use trogonai_harness_host::Host;
use trogonai_harness_subagent::child_limit::ChildLimit;
use trogonai_harness_subagent::command::{
    Command, CommandInput, ConfigureInput, CreateInput, InspectInput, InspectWaitInput, InspectWaitUntil,
    LifecycleInput, MessageInput, MessageMilestoneInput, MessageSendInput, RelationshipInput,
};
use trogonai_harness_subagent::limits::{
    MAX_AGENT_NAME_BYTES, MAX_INSPECT_WAIT_MS, MAX_INSTRUCTIONS_BYTES, MAX_MESSAGE_BYTES, MAX_MILESTONES,
    MAX_MODEL_BYTES, MAX_NAME_BYTES, MAX_PAGE_LIMIT, MAX_PROMPT_BYTES, MAX_STOP_CONDITIONS,
};
use trogonai_harness_subagent::model_contract::{
    MessageInput as RequestMessageInput, ModelRequest, RequestInput, RunInput, validate_request,
};
use trogonai_harness_subagent::notification::{NotificationPolicyInput, StopCondition, TerminalEvents};
use trogonai_harness_subagent::{
    ChildAccess, ChildIsolation, InspectSection, LifecycleAction, Mode, Outcome, RelationshipAction, SubagentProvider,
};
use trogonai_harness_types::ToolActivityKind;
use trogonai_harness_types::config::{EffortName, ReasoningEffort};

mod constants;
use constants::SUBAGENT_DESCRIPTION;

/// The reason a call's arguments were not a command at all.
///
/// Ahead of the domain's own refusals, which are about what a command asks for.
/// These are about the JSON: a field nobody described, a value of a type the
/// field cannot hold, a required field that is missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum DecodeError {
    /// The arguments were not an object.
    #[error("the arguments are not an object")]
    InvalidRoot,
    /// There was no command in them.
    #[error("no command was given")]
    MissingCommand,
    /// Something was named that this tool does not have.
    #[error("that is not a field of this call")]
    UnknownField,
    /// A field held something it cannot hold.
    #[error("that is not what that field holds")]
    InvalidFieldType,
    /// A field that has to be there was not.
    #[error("a required field is missing")]
    MissingField,
    /// A field held a word that is not one of the words it may hold.
    #[error("that is not one of the values that field may hold")]
    InvalidEnum,
    /// A number was out of range, or not whole.
    #[error("that is not a number that field may hold")]
    InvalidInteger,
}

impl DecodeError {
    /// The code this refusal is reported to the model under.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidRoot => "invalid_root",
            Self::MissingCommand => "missing_command",
            Self::UnknownField => "unknown_field",
            Self::InvalidFieldType => "invalid_field_type",
            Self::MissingField => "missing_field",
            Self::InvalidEnum => "invalid_enum",
            Self::InvalidInteger => "invalid_integer",
        }
    }
}

/// Reads the arguments of one `subagent` call as a checked command.
///
/// # Errors
///
/// [`DecodeError`] when the arguments are not the shape of a call, and the
/// code of a [`trogonai_harness_subagent::ValidationError`] when they are that shape but not
/// a command.
pub fn decode(arguments: &Value) -> Result<Command, &'static str> {
    let input = parse_root(arguments).map_err(DecodeError::code)?;
    Command::validated(input).map_err(trogonai_harness_subagent::ValidationError::code)
}

/// One decoded call: a manager command or a managed request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    /// The `command` form, carried out by the manager.
    Command(Command),
    /// The `request` form, carried out as managed work.
    Request(ModelRequest),
}

impl Call {
    /// Whether the child this call starts asked for a worktree of its own.
    #[must_use]
    pub fn isolation(&self) -> ChildIsolation {
        match self {
            Self::Request(request) => request.isolation(),
            Self::Command(Command::Create(create)) => create.configuration.isolation,
            Self::Command(_) => ChildIsolation::Shared,
        }
    }
}

/// Reads the arguments of one `subagent` call in either form.
///
/// # Errors
///
/// The code of whatever made the arguments not a call.
pub fn decode_call(arguments: &Value) -> Result<Call, &'static str> {
    let is_request = arguments
        .as_object()
        .is_some_and(|root| root.contains_key("request") || root.contains_key("action"));
    if is_request {
        decode_request(arguments).map(Call::Request)
    } else {
        decode(arguments).map(Call::Command)
    }
}

/// Reads the arguments of one `subagent` call as a checked managed request.
///
/// # Errors
///
/// The code of a [`DecodeError`] or a
/// [`trogonai_harness_subagent::model_contract::ModelValidationError`].
pub fn decode_request(arguments: &Value) -> Result<ModelRequest, &'static str> {
    let input = parse_request_root(arguments).map_err(DecodeError::code)?;
    validate_request(input).map_err(trogonai_harness_subagent::model_contract::ModelValidationError::code)
}

fn parse_request_root(value: &Value) -> Result<RequestInput, DecodeError> {
    let root = value.as_object().ok_or(DecodeError::InvalidRoot)?;
    // Some function-calling formats cannot nest an object, so they send the
    // required `request` key empty and every real field beside it. With
    // `action` at the top there is only one thing such a call can mean, and
    // reading it as the flat form beats refusing it until the model gives up
    // and drops fields (a live run lost `isolation` that way).
    let flattened_beside_empty_request = root.contains_key("action")
        && root
            .get("request")
            .is_some_and(|request| request.is_null() || request.as_str() == Some(""));
    let request = match root.get("request") {
        Some(request) if !flattened_beside_empty_request => {
            reject_unknown(root, &["request"])?;
            object(request)?
        }
        _ => root,
    };
    // The flat form carries its empty `request` key beside the real fields.
    let fields = |names: &[&'static str]| -> Vec<&'static str> {
        names
            .iter()
            .copied()
            .chain(flattened_beside_empty_request.then_some("request"))
            .collect()
    };
    match required_string(request, "action")?.as_str() {
        "run" => {
            reject_unknown(
                request,
                &fields(&["action", "task", "model", "effort", "access", "isolation"]),
            )?;
            Ok(RequestInput::Run(RunInput {
                task: required_string(request, "task")?,
                model: optional_string(request, "model")?,
                effort: optional_string(request, "effort")?,
                access: parse_optional_access(request)?,
                isolation: parse_optional_isolation(request)?,
            }))
        }
        "message" => {
            reject_unknown(
                request,
                &fields(&["action", "agent", "instructions", "message", "model", "effort"]),
            )?;
            Ok(RequestInput::Message(RequestMessageInput {
                agent: required_string(request, "agent")?,
                instructions: optional_string(request, "instructions")?,
                message: required_string(request, "message")?,
                model: optional_string(request, "model")?,
                effort: optional_string(request, "effort")?,
            }))
        }
        _ => Err(DecodeError::InvalidEnum),
    }
}

fn parse_root(value: &Value) -> Result<CommandInput, DecodeError> {
    let root = value.as_object().ok_or(DecodeError::InvalidRoot)?;
    reject_unknown(root, &["command"])?;
    let command = object(root.get("command").ok_or(DecodeError::MissingCommand)?)?;
    reject_unknown(
        command,
        &["create", "inspect", "message", "relationship", "configure", "lifecycle"],
    )?;
    Ok(CommandInput {
        create: command.get("create").map(parse_create).transpose()?,
        inspect: command.get("inspect").map(parse_inspect).transpose()?,
        message: command.get("message").map(parse_message).transpose()?,
        relationship: command.get("relationship").map(parse_relationship).transpose()?,
        configure: command.get("configure").map(parse_configure).transpose()?,
        lifecycle: command.get("lifecycle").map(parse_lifecycle).transpose()?,
    })
}

fn parse_create(value: &Value) -> Result<CreateInput, DecodeError> {
    let object = object(value)?;
    reject_unknown(
        object,
        &[
            "name",
            "mode",
            "prompt",
            "model",
            "effort",
            "permission_mode",
            "notifications",
            "access",
            "isolation",
        ],
    )?;
    Ok(CreateInput {
        name: optional_string(object, "name")?,
        mode: optional_string(object, "mode")?
            .map(|raw| parse_mode(&raw))
            .transpose()?,
        prompt: optional_string(object, "prompt")?,
        model: optional_string(object, "model")?,
        effort: parse_optional_effort(object)?,
        permission_mode: parse_optional_permission_mode(object)?,
        notifications: object.get("notifications").map(parse_notifications).transpose()?,
        access: parse_optional_access(object)?,
        isolation: parse_optional_isolation(object)?,
    })
}

fn parse_inspect(value: &Value) -> Result<InspectInput, DecodeError> {
    let object = object(value)?;
    reject_unknown(object, &["id", "sections", "cursor", "limit", "wait"])?;
    Ok(InspectInput {
        id: optional_string(object, "id")?,
        sections: object
            .get("sections")
            .map(parse_inspect_sections)
            .transpose()?
            .unwrap_or_default(),
        cursor: optional_string(object, "cursor")?,
        limit: object.get("limit").map(positive_usize).transpose()?,
        wait: object.get("wait").map(parse_inspect_wait).transpose()?,
    })
}

fn parse_inspect_wait(value: &Value) -> Result<InspectWaitInput, DecodeError> {
    let object = object(value)?;
    reject_unknown(object, &["until", "after_generation", "timeout_ms"])?;
    Ok(InspectWaitInput {
        until: match optional_string(object, "until")?.as_deref() {
            None => None,
            Some("settled") => Some(InspectWaitUntil::Settled),
            Some(_) => return Err(DecodeError::InvalidEnum),
        },
        after_generation: object.get("after_generation").map(non_negative_u64).transpose()?,
        timeout_ms: object.get("timeout_ms").map(positive_u64).transpose()?,
    })
}

fn parse_message(value: &Value) -> Result<MessageInput, DecodeError> {
    let object = object(value)?;
    reject_unknown(object, &["send", "milestone"])?;
    Ok(MessageInput {
        send: object.get("send").map(parse_send).transpose()?,
        milestone: object.get("milestone").map(parse_milestone).transpose()?,
    })
}

fn parse_send(value: &Value) -> Result<MessageSendInput, DecodeError> {
    let object = object(value)?;
    reject_unknown(object, &["id", "content"])?;
    Ok(MessageSendInput {
        id: required_string(object, "id")?,
        content: required_string(object, "content")?,
    })
}

fn parse_milestone(value: &Value) -> Result<MessageMilestoneInput, DecodeError> {
    let object = object(value)?;
    reject_unknown(object, &["name"])?;
    Ok(MessageMilestoneInput {
        name: required_string(object, "name")?,
    })
}

fn parse_relationship(value: &Value) -> Result<RelationshipInput, DecodeError> {
    let object = object(value)?;
    reject_unknown(object, &["action", "id", "parent_id"])?;
    let action = match required_string(object, "action")?.as_str() {
        "attach" => RelationshipAction::Attach,
        "detach" => RelationshipAction::Detach,
        "reparent" => RelationshipAction::Reparent,
        _ => return Err(DecodeError::InvalidEnum),
    };
    Ok(RelationshipInput {
        action,
        id: required_string(object, "id")?,
        parent_id: optional_string(object, "parent_id")?,
    })
}

fn parse_configure(value: &Value) -> Result<ConfigureInput, DecodeError> {
    let object = object(value)?;
    reject_unknown(
        object,
        &["id", "name", "model", "effort", "permission_mode", "notifications"],
    )?;
    Ok(ConfigureInput {
        id: required_string(object, "id")?,
        name: optional_string(object, "name")?,
        model: optional_string(object, "model")?,
        effort: parse_optional_effort(object)?,
        permission_mode: parse_optional_permission_mode(object)?,
        notifications: object.get("notifications").map(parse_notifications).transpose()?,
    })
}

fn parse_lifecycle(value: &Value) -> Result<LifecycleInput, DecodeError> {
    let object = object(value)?;
    reject_unknown(object, &["id", "action"])?;
    let action = match required_string(object, "action")?.as_str() {
        "cancel" => LifecycleAction::Cancel,
        "resume" => LifecycleAction::Resume,
        "close" => LifecycleAction::Close,
        "reopen" => LifecycleAction::Reopen,
        _ => return Err(DecodeError::InvalidEnum),
    };
    Ok(LifecycleInput {
        id: required_string(object, "id")?,
        action,
    })
}

fn parse_notifications(value: &Value) -> Result<NotificationPolicyInput, DecodeError> {
    let object = object(value)?;
    reject_unknown(
        object,
        &[
            "terminal",
            "milestones",
            "report_interval_ms",
            "report_duration_ms",
            "stop_conditions",
        ],
    )?;
    let mut result = NotificationPolicyInput::default();
    if let Some(raw) = object.get("terminal") {
        result.terminal = parse_terminal(raw)?;
    }
    if let Some(raw) = object.get("milestones") {
        result.milestones = parse_string_array(raw)?;
    }
    if let Some(raw) = object.get("report_interval_ms") {
        result.report_interval_ms = Some(positive_u64(raw)?);
    }
    if let Some(raw) = object.get("report_duration_ms") {
        result.report_duration_ms = Some(positive_u64(raw)?);
    }
    if let Some(raw) = object.get("stop_conditions") {
        result.stop_conditions = parse_stop_conditions(raw)?;
    }
    Ok(result)
}

fn parse_terminal(value: &Value) -> Result<TerminalEvents, DecodeError> {
    let object = object(value)?;
    reject_unknown(object, &["completed", "failed", "cancelled"])?;
    let mut result = TerminalEvents::default();
    if let Some(raw) = object.get("completed") {
        result.completed = boolean(raw)?;
    }
    if let Some(raw) = object.get("failed") {
        result.failed = boolean(raw)?;
    }
    if let Some(raw) = object.get("cancelled") {
        result.cancelled = boolean(raw)?;
    }
    Ok(result)
}

fn parse_inspect_sections(value: &Value) -> Result<Vec<InspectSection>, DecodeError> {
    let entries = value.as_array().ok_or(DecodeError::InvalidFieldType)?;
    entries
        .iter()
        .map(|entry| match text(entry)? {
            "status" => Ok(InspectSection::Status),
            "messages" => Ok(InspectSection::Messages),
            "tool_activity" => Ok(InspectSection::ToolActivity),
            "events" => Ok(InspectSection::Events),
            "configuration" => Ok(InspectSection::Configuration),
            "relationship" => Ok(InspectSection::Relationship),
            _ => Err(DecodeError::InvalidEnum),
        })
        .collect()
}

fn parse_stop_conditions(value: &Value) -> Result<Vec<StopCondition>, DecodeError> {
    let entries = value.as_array().ok_or(DecodeError::InvalidFieldType)?;
    entries
        .iter()
        .map(|entry| match text(entry)? {
            "terminal" => Ok(StopCondition::Terminal),
            "duration_elapsed" => Ok(StopCondition::DurationElapsed),
            _ => Err(DecodeError::InvalidEnum),
        })
        .collect()
}

fn parse_string_array(value: &Value) -> Result<Vec<String>, DecodeError> {
    let entries = value.as_array().ok_or(DecodeError::InvalidFieldType)?;
    entries.iter().map(|entry| text(entry).map(str::to_owned)).collect()
}

fn parse_mode(raw: &str) -> Result<Mode, DecodeError> {
    match raw {
        "one_off" => Ok(Mode::OneOff),
        "persistent" => Ok(Mode::Persistent),
        _ => Err(DecodeError::InvalidEnum),
    }
}

fn parse_optional_effort(object: &Map<String, Value>) -> Result<Option<ReasoningEffort>, DecodeError> {
    let Some(raw) = optional_string(object, "effort")? else {
        return Ok(None);
    };
    raw.parse().map(Some).map_err(|_| DecodeError::InvalidEnum)
}

fn parse_optional_permission_mode(object: &Map<String, Value>) -> Result<Option<PermissionMode>, DecodeError> {
    match optional_string(object, "permission_mode")?.as_deref() {
        None => Ok(None),
        Some("ask") => Ok(Some(PermissionMode::Ask)),
        Some("auto") => Ok(Some(PermissionMode::Auto)),
        Some("yolo") => Ok(Some(PermissionMode::Yolo)),
        Some(_) => Err(DecodeError::InvalidEnum),
    }
}

fn parse_optional_access(object: &Map<String, Value>) -> Result<Option<ChildAccess>, DecodeError> {
    object
        .get("access")
        .map(|value| ChildAccess::parse(text(value)?).ok_or(DecodeError::InvalidEnum))
        .transpose()
}

fn parse_optional_isolation(object: &Map<String, Value>) -> Result<Option<ChildIsolation>, DecodeError> {
    object
        .get("isolation")
        .map(|value| ChildIsolation::parse(text(value)?).ok_or(DecodeError::InvalidEnum))
        .transpose()
}

fn object(value: &Value) -> Result<&Map<String, Value>, DecodeError> {
    value.as_object().ok_or(DecodeError::InvalidFieldType)
}

fn text(value: &Value) -> Result<&str, DecodeError> {
    value.as_str().ok_or(DecodeError::InvalidFieldType)
}

fn boolean(value: &Value) -> Result<bool, DecodeError> {
    value.as_bool().ok_or(DecodeError::InvalidFieldType)
}

fn required_string(object: &Map<String, Value>, key: &str) -> Result<String, DecodeError> {
    let value = object.get(key).ok_or(DecodeError::MissingField)?;
    text(value).map(str::to_owned)
}

fn optional_string(object: &Map<String, Value>, key: &str) -> Result<Option<String>, DecodeError> {
    object.get(key).map(|value| text(value).map(str::to_owned)).transpose()
}

fn positive_u64(value: &Value) -> Result<u64, DecodeError> {
    match value.as_u64() {
        Some(number) if number > 0 => Ok(number),
        _ => Err(DecodeError::InvalidInteger),
    }
}

fn non_negative_u64(value: &Value) -> Result<u64, DecodeError> {
    value.as_u64().ok_or(DecodeError::InvalidInteger)
}

fn positive_usize(value: &Value) -> Result<usize, DecodeError> {
    usize::try_from(positive_u64(value)?).map_err(|_| DecodeError::InvalidInteger)
}

fn reject_unknown(object: &Map<String, Value>, allowed: &[&str]) -> Result<(), DecodeError> {
    if object.keys().all(|name| allowed.contains(&name.as_str())) {
        Ok(())
    } else {
        Err(DecodeError::UnknownField)
    }
}

fn terminal_schema() -> ObjectSchema {
    ObjectSchema::Fields(Fields {
        properties: vec![
            Property::new("completed", PropertyValue::of(JsonType::Boolean)),
            Property::new("failed", PropertyValue::of(JsonType::Boolean)),
            Property::new("cancelled", PropertyValue::of(JsonType::Boolean)),
        ],
        additional_properties: Some(false),
        ..Fields::default()
    })
}

fn notifications_schema() -> ObjectSchema {
    ObjectSchema::Fields(Fields {
        properties: vec![
            Property::new("terminal", PropertyValue::Object(terminal_schema())),
            Property {
                max_items: Some(MAX_MILESTONES),
                ..Property::new("milestones", PropertyValue::list_of(JsonType::String))
            },
            at_least("report_interval_ms", 1),
            at_least("report_duration_ms", 1),
            Property {
                max_items: Some(MAX_STOP_CONDITIONS),
                ..Property::new(
                    "stop_conditions",
                    PropertyValue::ListOf {
                        json_type: JsonType::String,
                        enum_values: vec!["terminal".to_owned(), "duration_elapsed".to_owned()],
                    },
                )
            },
        ],
        additional_properties: Some(false),
        ..Fields::default()
    })
}

fn create_schema(worktrees: bool) -> ObjectSchema {
    ObjectSchema::Fields(Fields {
        properties: vec![
            bounded_text("name", MAX_NAME_BYTES),
            Property::new(
                "mode",
                PropertyValue::one_of(JsonType::String, ["one_off", "persistent"]),
            ),
            bounded_text("prompt", MAX_PROMPT_BYTES),
            bounded_text("model", MAX_MODEL_BYTES),
            bounded_text("effort", EffortName::MAX_BYTES),
            permission_mode_property("Child permission mode. Inherits the caller when omitted and cannot exceed it."),
            Property::new("notifications", PropertyValue::Object(notifications_schema())),
            access_property(),
        ]
        .into_iter()
        .chain(worktrees.then(isolation_property))
        .collect(),
        required: vec!["name".to_owned(), "mode".to_owned()],
        additional_properties: Some(false),
        ..Fields::default()
    })
}

fn inspect_wait_schema() -> ObjectSchema {
    ObjectSchema::Fields(Fields {
        properties: vec![
            Property::new("until", PropertyValue::one_of(JsonType::String, ["settled"]))
                .described("Wait until a persistent child is idle or the child reaches another non-running terminal/recovery state."),
            Property {
                minimum: Some(0),
                ..Property::new("after_generation", PropertyValue::of(JsonType::Integer))
            }
            .described("Optional durable generation that must be exceeded before the wait can complete."),
            Property::new("timeout_ms", PropertyValue::of(JsonType::Integer))
                .between(1, MAX_INSPECT_WAIT_MS)
                .described("Bounded wait deadline in milliseconds. A timeout returns the latest inspection with status wait_timed_out."),
        ],
        required: vec!["until".to_owned(), "timeout_ms".to_owned()],
        additional_properties: Some(false),
        ..Fields::default()
    })
}

fn inspect_schema() -> ObjectSchema {
    ObjectSchema::Fields(Fields {
        properties: vec![
            named("id"),
            Property {
                min_items: Some(1),
                max_items: Some(InspectSection::ALL.len()),
                ..Property::new(
                    "sections",
                    PropertyValue::ListOf {
                        json_type: JsonType::String,
                        enum_values: InspectSection::ALL
                            .iter()
                            .map(|section| section.label().to_owned())
                            .collect(),
                    },
                )
            }
            .described(
                "Which parts to return; ask only for what you need. status is the child's state and, when it failed, the latest retained failure reason. messages is queued work and recent committed child conversation. tool_activity is recent persisted tool phases.",
            ),
            named("cursor"),
            Property::new("limit", PropertyValue::of(JsonType::Integer))
                .between(1, MAX_PAGE_LIMIT as u64),
            Property::new("wait", PropertyValue::Object(inspect_wait_schema())).described(
                "Optional condition-driven same-turn wait. Requires the status section and cannot be combined with a cursor.",
            ),
        ],
        required: vec!["id".to_owned(), "sections".to_owned()],
        additional_properties: Some(false),
        ..Fields::default()
    })
}

fn send_schema() -> ObjectSchema {
    ObjectSchema::Fields(Fields {
        properties: vec![named("id"), bounded_text("content", MAX_MESSAGE_BYTES)],
        required: vec!["id".to_owned(), "content".to_owned()],
        additional_properties: Some(false),
        ..Fields::default()
    })
}

fn milestone_schema() -> ObjectSchema {
    ObjectSchema::Fields(Fields {
        properties: vec![bounded_text("name", MAX_NAME_BYTES)],
        required: vec!["name".to_owned()],
        additional_properties: Some(false),
        ..Fields::default()
    })
}

fn message_schema() -> ObjectSchema {
    exactly_one(vec![
        Property::new("send", PropertyValue::Object(send_schema()))
            .described("Ordinary content for the child. Chat content always goes here."),
        Property::new("milestone", PropertyValue::Object(milestone_schema()))
            .described("Emits a configured milestone by name. Never chat content; that is send."),
    ])
}

fn relationship_schema() -> ObjectSchema {
    ObjectSchema::Fields(Fields {
        properties: vec![
            Property::new(
                "action",
                PropertyValue::one_of(JsonType::String, ["attach", "detach", "reparent"]),
            ),
            named("id"),
            named("parent_id"),
        ],
        required: vec!["action".to_owned(), "id".to_owned()],
        additional_properties: Some(false),
        ..Fields::default()
    })
}

fn configure_schema() -> ObjectSchema {
    ObjectSchema::Fields(Fields {
        properties: vec![
            named("id"),
            bounded_text("name", MAX_NAME_BYTES),
            bounded_text("model", MAX_MODEL_BYTES),
            bounded_text("effort", EffortName::MAX_BYTES),
            permission_mode_property("New child permission mode. Cannot exceed the caller's current mode."),
            Property::new("notifications", PropertyValue::Object(notifications_schema())),
        ],
        required: vec!["id".to_owned()],
        additional_properties: Some(false),
        ..Fields::default()
    })
}

fn lifecycle_schema() -> ObjectSchema {
    ObjectSchema::Fields(Fields {
        properties: vec![
            named("id"),
            Property::new(
                "action",
                PropertyValue::one_of(JsonType::String, ["cancel", "resume", "close", "reopen"]),
            ),
        ],
        required: vec!["id".to_owned(), "action".to_owned()],
        additional_properties: Some(false),
        ..Fields::default()
    })
}

/// The `command` form as the model is shown it on every request.
///
/// Every request resends this, and `command` is the rarely used manager API,
/// so its large branches show only what a call needs: their required fields,
/// and one sentence naming the optional ones. The decoder, not this schema,
/// decides what a call may carry, so a call using an optional field the
/// schema does not spell out is accepted as before, and one that gets a
/// branch wrong is answered with that branch's full shape
/// ([`full_branch_shape`]). The small branches are shown whole.
fn advertised_command_schema(worktrees: bool) -> ObjectSchema {
    let summary = |required: Vec<Property>, required_names: &[&str]| {
        ObjectSchema::Fields(Fields {
            properties: required,
            required: required_names.iter().map(|name| (*name).to_owned()).collect(),
            ..Fields::default()
        })
    };
    let inspect_sections = match inspect_schema() {
        ObjectSchema::Fields(fields) => fields
            .properties
            .into_iter()
            .filter(|property| property.name == "id" || property.name == "sections")
            .collect(),
        ObjectSchema::OneOf(_) => unreachable!("inspect is one object"),
    };
    exactly_one(vec![
        Property::new(
            "create",
            PropertyValue::Object(summary(
                [
                    bounded_text("name", MAX_NAME_BYTES),
                    Property::new(
                        "mode",
                        PropertyValue::one_of(JsonType::String, ["one_off", "persistent"]),
                    ),
                ]
                .into_iter()
                .chain(worktrees.then(isolation_property))
                .collect(),
                &["name", "mode"],
            )),
        )
        .described("Start a child and return its handle without waiting. Also takes prompt, model, effort, permission_mode (never above yours), notifications and access (read_only narrows tools)."),
        Property::new(
            "inspect",
            PropertyValue::Object(summary(inspect_sections, &["id", "sections"])),
        )
        .described("Read a child. Also takes cursor, limit and wait {until: settled, timeout_ms, after_generation}; wait needs the status section and no cursor."),
        Property::new("message", PropertyValue::Object(message_schema())),
        Property::new("relationship", PropertyValue::Object(relationship_schema())),
        Property::new(
            "configure",
            PropertyValue::Object(summary(vec![named("id")], &["id"])),
        )
        .described("Change a child. Also takes name, model, effort, permission_mode (never above yours) and notifications."),
        Property::new("lifecycle", PropertyValue::Object(lifecycle_schema())),
    ])
}

/// The whole shape of one `command` branch, sent back with a refusal of a
/// call that named that branch but did not fit it.
fn full_branch_shape(branch: &str, worktrees: bool) -> Option<ObjectSchema> {
    match branch {
        "create" => Some(create_schema(worktrees)),
        "inspect" => Some(inspect_schema()),
        "message" => Some(message_schema()),
        "relationship" => Some(relationship_schema()),
        "configure" => Some(configure_schema()),
        "lifecycle" => Some(lifecycle_schema()),
        _ => None,
    }
}

/// Why a call was refused: which fields it carried that nothing expects, and
/// the shape it should have had.
///
/// A refusal code alone left a model that had put `action` beside `request`
/// guessing, so this names the stray fields and shows the form to send.
fn correction(arguments: &Value, worktrees: bool) -> Option<String> {
    let root = arguments.as_object()?;
    if root.contains_key("request") || root.contains_key("action") {
        request_correction(root, worktrees)
    } else {
        command_correction(root, worktrees)
    }
}

fn request_correction(root: &Map<String, Value>, worktrees: bool) -> Option<String> {
    let (request, mut note) = match root.get("request") {
        Some(request) => {
            let stray = unexpected(root, &["request"]);
            let note = (!stray.is_empty())
                .then(|| format!("{stray} belong inside request, as {{\"request\": {{\"action\": ...}}}}. "));
            (request.as_object(), note)
        }
        None => (Some(root), None),
    };
    // A flattened call carries its action beside `request` rather than in it.
    let action = request
        .and_then(|request| request.get("action"))
        .or_else(|| root.get("action"))
        .and_then(Value::as_str)
        .filter(|action| ["run", "message"].contains(action));
    let Some(action) = action else {
        let shape = request_schema(worktrees).to_json();
        return Some(format!(
            "{}request.action is run or message. request takes this shape: {shape}",
            note.unwrap_or_default()
        ));
    };
    let shape = request_variant(action, worktrees);
    if let (Some(request), None) = (request, &note) {
        let stray = unexpected(request, &field_names(&shape));
        if !stray.is_empty() {
            note = Some(format!("request.{action} has no field {stray}. "));
        }
    }
    Some(format!(
        "{}request.{action} takes this shape: {}",
        note.unwrap_or_default(),
        shape.to_json()
    ))
}

fn command_correction(root: &Map<String, Value>, worktrees: bool) -> Option<String> {
    let command = root.get("command")?.as_object()?;
    let (branch, value, shape) = command
        .iter()
        .find_map(|(branch, value)| full_branch_shape(branch, worktrees).map(|shape| (branch, value, shape)))?;
    let stray = unexpected(root, &["command"]);
    let inner = value
        .as_object()
        .map(|object| unexpected(object, &field_names(&shape)))
        .unwrap_or_default();
    let note = if !stray.is_empty() {
        format!("{stray} belong inside command. ")
    } else if !inner.is_empty() {
        format!("command.{branch} has no field {inner}. ")
    } else {
        String::new()
    };
    Some(format!("{note}command.{branch} takes this shape: {}", shape.to_json()))
}

/// The fields of `object` that are not among `allowed`, quoted for a model.
fn unexpected(object: &Map<String, Value>, allowed: &[&str]) -> String {
    object
        .keys()
        .filter(|key| !allowed.contains(&key.as_str()))
        .map(|key| format!("`{key}`"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The names of the fields an object schema describes.
fn field_names(schema: &ObjectSchema) -> Vec<&str> {
    match schema {
        ObjectSchema::Fields(fields) => fields
            .properties
            .iter()
            .map(|property| property.name.as_str())
            .collect(),
        ObjectSchema::OneOf(variants) => variants.iter().flat_map(field_names).collect(),
    }
}

/// The model-facing `request` form: one of `run` or `message`.
fn request_schema(worktrees: bool) -> ObjectSchema {
    ObjectSchema::OneOf(vec![
        request_variant("run", worktrees),
        request_variant("message", worktrees),
    ])
}

/// The `request` form for one action: `message` for that word, `run` for any other.
fn request_variant(action: &str, worktrees: bool) -> ObjectSchema {
    let action_field = |word: &str| Property::new("action", PropertyValue::one_of(JsonType::String, [word]));
    let model = |applies: &str| {
        bounded_text("model", MAX_MODEL_BYTES).described(format!(
            "Optional model {applies}. Inherits the parent's model when omitted."
        ))
    };
    let effort = |applies: &str| {
        bounded_text("effort", 32).described(format!(
            "Optional reasoning effort {applies}. Inherits the parent's effort when omitted."
        ))
    };
    if action == "message" {
        return ObjectSchema::Fields(Fields {
            properties: vec![
                action_field("message"),
                bounded_text("agent", MAX_AGENT_NAME_BYTES).described(
                    "Stable lowercase name for one persistent conversation in this parent session. A new valid name creates it; later calls continue it.",
                ),
                bounded_text("instructions", MAX_INSTRUCTIONS_BYTES).described(
                    "Optional persistent instructions for this child. Replaces its child-specific system overlay before this message when idle; rejected while the child is working. Omit to preserve the overlay or send live feedback. Cannot replace trogonai's trusted base prompt or widen authority.",
                ),
                bounded_text("message", MAX_MESSAGE_BYTES).described(
                    "Message for that named agent: creates it on first use, continues an idle conversation, or queues feedback for a working child. Do not resend merely to poll for completion.",
                ),
                model("applied when this message creates the child"),
                effort("applied when this message creates the child"),
            ],
            required: vec!["action".to_owned(), "agent".to_owned(), "message".to_owned()],
            additional_properties: Some(false),
            ..Fields::default()
        });
    }
    ObjectSchema::Fields(Fields {
        properties: vec![
            action_field("run"),
            bounded_text("task", MAX_PROMPT_BYTES)
                .described("One complete task for a temporary child. The child accepts no follow-up."),
            model("for this child"),
            effort("for this child"),
            access_property(),
        ]
        .into_iter()
        .chain(worktrees.then(isolation_property))
        .collect(),
        required: vec!["action".to_owned(), "task".to_owned()],
        additional_properties: Some(false),
        ..Fields::default()
    })
}

/// An object carrying exactly one of these fields and nothing else.
fn exactly_one(properties: Vec<Property>) -> ObjectSchema {
    ObjectSchema::Fields(Fields {
        properties,
        additional_properties: Some(false),
        min_properties: Some(1),
        max_properties: Some(1),
        ..Fields::default()
    })
}

/// A field naming something, which is text and is never empty.
fn named(name: &str) -> Property {
    Property {
        min_length: Some(1),
        ..Property::new(name, PropertyValue::of(JsonType::String))
    }
}

/// A field of text this domain bounds.
fn bounded_text(name: &str, longest: usize) -> Property {
    Property::new(name, PropertyValue::of(JsonType::String)).text_between(1, longest)
}

/// A whole number with a floor and no ceiling.
fn at_least(name: &str, smallest: u64) -> Property {
    Property {
        minimum: Some(smallest),
        ..Property::new(name, PropertyValue::of(JsonType::Integer))
    }
}

/// The access field, the same wherever a child is started.
///
/// Said here rather than in [`SUBAGENT_DESCRIPTION`], which has no room left.
fn access_property() -> Property {
    Property::new(
        "access",
        PropertyValue::one_of(JsonType::String, ChildAccess::ALL.map(ChildAccess::label)),
    )
    .described(
        "full (default): your tools. read_only: tools that change nothing (no edits, shell or MCP); safe to run several at once. Fixed for the child's life.",
    )
}

/// The tool's input schema, naming the isolation field only when `worktrees` is set.
fn input_schema(worktrees: bool) -> Value {
    exactly_one(vec![
        Property::new("command", PropertyValue::Object(advertised_command_schema(worktrees))),
        Property::new("request", PropertyValue::Object(request_schema(worktrees))),
    ])
    .to_json()
}

/// The isolation field, offered only where the host can make a worktree.
fn isolation_property() -> Property {
    Property::new(
        "isolation",
        PropertyValue::one_of(
            JsonType::String,
            ChildIsolation::ALL.map(ChildIsolation::label),
        ),
    )
    .described(
        "shared (default): your checkout. worktree: its own git branch and worktree from your HEAD (your uncommitted changes are not copied), for children that edit files in parallel. The result names the branch; nothing is merged for you.",
    )
}

/// The permission mode field, which differs only in what it is for.
fn permission_mode_property(description: &str) -> Property {
    Property::new(
        "permission_mode",
        PropertyValue::one_of(
            JsonType::String,
            [
                PermissionMode::Ask.label(),
                PermissionMode::Auto.label(),
                PermissionMode::Yolo.label(),
            ],
        ),
    )
    .described(description)
}

/// The answer to a call that never reached whatever manages children.
fn refusal(invocation_id: &str, code: &str) -> ToolError {
    ToolError::Failed(Outcome::refused(invocation_id, code, false).render())
}

/// Manages child sessions on the model's behalf.
pub struct SubagentTool {
    spec: ToolSpec,
    provider: Option<Arc<dyn SubagentProvider>>,
    /// Whether children may ask for a worktree of their own, which only a
    /// host that can run git offers.
    worktrees: bool,
}

impl std::fmt::Debug for SubagentTool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SubagentTool")
            .field("provider", &self.provider.is_some())
            .finish_non_exhaustive()
    }
}

impl Default for SubagentTool {
    fn default() -> Self {
        Self::new()
    }
}

impl SubagentTool {
    /// The tool as it ships, with nothing managing children.
    #[must_use]
    pub fn new() -> Self {
        Self {
            spec: ToolSpec {
                name: shipped_name("subagent"),
                description: SUBAGENT_DESCRIPTION.to_owned(),
                input_schema: input_schema(false),
                risk: ToolRisk::Reversible,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
            provider: None,
            worktrees: false,
        }
    }

    /// The same tool, offering children a worktree of their own when `worktrees` is set.
    ///
    /// Only a host that can run git should offer it: without one, every
    /// isolated call is refused, and a field the model cannot use costs bytes
    /// on every request.
    #[must_use]
    pub fn offering_worktrees(mut self, worktrees: bool) -> Self {
        self.spec.input_schema = input_schema(worktrees);
        self.worktrees = worktrees;
        self
    }

    /// The same tool, run by whatever is managing children.
    #[must_use]
    pub fn managed_by(mut self, provider: Arc<dyn SubagentProvider>) -> Self {
        self.provider = Some(provider);
        self
    }
}

/// Reads the `error_code` [`Outcome::render`] already put in a failed call's body and turns it
/// into the detail [`Tool::failure_detail`] exists to carry.
///
/// The match arms below are every `error_code` string that appears anywhere
/// under `trogonai-harness-subagent`/`trogonai-harness-tools` in this tree today, not an enum: the
/// producer side (`terminal_result` in
/// `trogonai_harness_subagent/src/tool_host/managed.rs`) hands back a plain
/// `Option<String>`, so nothing here is compiler-checked against it. A code
/// added there without a matching arm here does not fail to compile; it
/// silently falls through to `None`, indistinguishable from a genuinely
/// unrecognized code. This mapping is complete as of this tree and has no
/// mechanism to stay complete, except for the [`ChildLimit`] codes, which are
/// read back through that enum so a limit added there is described here too.
pub(crate) fn failure_detail(body: &str) -> Option<String> {
    let document: Value = serde_json::from_str(body).ok()?;
    let code = document.get("error_code")?.as_str()?;
    let detail = match code {
        "child_failed" => "the child turn ran and reported failure",
        "child_cancelled" => "the child turn was cancelled before it finished",
        "child_interrupted" => "the child turn was interrupted before it finished",
        "child_result_unavailable" => "the child turn finished but left no result to report",
        "child_busy" => "the child is still running an earlier request",
        "child_missing" => "no child with that id exists",
        "child_not_persistent" => "the child is not a persistent session",
        "child_unavailable" => "the child is not available to receive this request",
        "caller_unavailable" => "the caller that owns this child is no longer available",
        "session_unavailable" => "the session backing this child is not available",
        "state_unavailable" => "the child's state could not be read",
        "host_unavailable" => "no subagent host is installed for this run",
        "missing_command" => "the call carried no command to run",
        "invalid_enum" => "the call named a mode or field this host does not recognize",
        "result_too_large" => "the child's result was too large to report",
        "isolation_unavailable" => {
            "a worktree could not be made for the child, so it was not started; omit isolation to run it in your checkout, or fix what the reason names"
        }
        other => return ChildLimit::from_code(other).map(|limit| limit.guidance().to_owned()),
    };
    Some(detail.to_owned())
}

#[async_trait(?Send)]
impl Tool for SubagentTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn is_available(&self, _host: &Host) -> bool {
        self.provider.is_some()
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Subagent)
            .labelled("Managing", "Managed")
            .naming(LabelArgKind::None, "subagent")
    }

    fn call_reads_only(&self, arguments: &Value) -> bool {
        matches!(decode_call(arguments), Ok(Call::Command(Command::Inspect(_))))
    }

    fn failure_detail(&self, body: &str) -> Option<String> {
        failure_detail(body)
    }

    async fn call(&self, arguments: Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let invocation_id = context.call_id.as_str();
        let call = match decode_call(&arguments) {
            Ok(call) => call,
            Err(code) => {
                // A refused call carries the fields that did not belong and the
                // full shape to correct by, since the schema shows `command`
                // only in summary.
                return Err(ToolError::Failed(
                    Outcome::refused(invocation_id, code, false)
                        .with_reason(correction(&arguments, self.worktrees))
                        .render(),
                ));
            }
        };
        // The schema never offered isolation here, so a call naming it is
        // refused before anything starts rather than run in the parent's
        // checkout, which is the one thing an isolated child was asked not to do.
        if !self.worktrees && call.isolation() == ChildIsolation::Worktree {
            return Err(refusal(invocation_id, "isolation_unavailable"));
        }
        let Some(provider) = self.provider.as_ref() else {
            return Err(refusal(invocation_id, "host_unavailable"));
        };
        let outcome = match &call {
            // The call's span goes with it, so a child it starts reports its
            // turns under this call in the parent's trace.
            Call::Command(command) => provider.execute(command, &context.call_id, context.trace_parent).await,
            Call::Request(request) => {
                provider
                    .execute_request(request, &context.call_id, context.trace_parent)
                    .await
            }
        };
        let body = outcome.render();
        if outcome.ok() {
            Ok(ToolOutcome::text(body))
        } else {
            Err(ToolError::Failed(body))
        }
    }
}

#[cfg(test)]
mod tests;
