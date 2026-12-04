//! MCP prompt hooks: context a session pulls from one of its own MCP tools.
//!
//! A client names, per session, an MCP tool on one of the session's MCP
//! servers and the points at which the host calls it. Whatever text the tool
//! returns is queued as steering for the running turn, so the model reads it
//! at its next model call without interrupting a reply in progress. The
//! contract is generic: nothing here knows what the tool is for.
//!
//! The option is `_meta.trogonai.promptHooks` on `session/new`,
//! `session/load` and `session/resume`; the shape, the result mapping and the
//! wake method are documented in `docs/reference/protocols.md`.
//!
//! A hook never fails a turn. A call that errors, times out or returns
//! something that maps to no text is traced and the turn continues as if the
//! hook had returned nothing.

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use std::time::Duration;

use serde_json::{Map, Value};
use thiserror::Error;
use trogonai_harness_types::ContentHash;

mod constants;
pub use constants::{DEFAULT_TIMEOUT, MAX_CONTEXT_BYTES, MAX_HOOKS, MAX_TIMEOUT, PROMPT_HOOKS_FIELD};
use constants::{HOOK_OUTPUT_CONTEXT, MAX_PENDING, MAX_REMEMBERED, MAX_WAKE_EVERY, MIN_WAKE_EVERY, VARIABLES};

/// Where in a session's life a prompt hook is called.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HookPoint {
    /// Before the first model call of a turn.
    TurnStart,
    /// Before each model call that follows tool results.
    ToolResult,
    /// After the model's final answer, before the turn closes. Context found
    /// here continues the turn once.
    Stop,
    /// When the client sends `_libtrogonai/wake` for an idle session, and
    /// every `wakeEveryMs` while the session is idle.
    Wake,
}

impl HookPoint {
    const ALL: [Self; 4] = [Self::TurnStart, Self::ToolResult, Self::Stop, Self::Wake];

    /// The name the point is configured and templated under.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::TurnStart => "turn_start",
            Self::ToolResult => "tool_result",
            Self::Stop => "stop",
            Self::Wake => "wake",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|point| point.name() == name)
    }
}

/// Why a `promptHooks` option was refused.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PromptHookConfigError {
    /// The option, a hook, or a nested member was not the JSON type required.
    #[error("_meta.trogonai.promptHooks{path} must be {expected}")]
    WrongType {
        /// Where under `promptHooks` the value sits.
        path: String,
        /// What it should have been.
        expected: &'static str,
    },
    /// A required member is missing or empty.
    #[error("_meta.trogonai.promptHooks{path} is required")]
    Missing {
        /// Where under `promptHooks` the value belongs.
        path: String,
    },
    /// A member this contract does not define.
    #[error("_meta.trogonai.promptHooks{path} is not a known member")]
    Unknown {
        /// Where under `promptHooks` the member sits.
        path: String,
    },
    /// A point name outside the four defined ones.
    #[error("_meta.trogonai.promptHooks{path}: unknown point {name:?}; expected turn_start, tool_result, stop or wake")]
    UnknownPoint {
        /// Where under `promptHooks` the point sits.
        path: String,
        /// The name given.
        name: String,
    },
    /// More hooks than [`MAX_HOOKS`].
    #[error("_meta.trogonai.promptHooks.hooks names more than {MAX_HOOKS} hooks")]
    TooMany,
    /// A timeout of zero or above [`MAX_TIMEOUT`].
    #[error("_meta.trogonai.promptHooks{path}.timeoutMs must be 1..=30000")]
    Timeout {
        /// Which hook.
        path: String,
    },
    /// A `wakeEveryMs` outside [`MIN_WAKE_EVERY`]..=[`MAX_WAKE_EVERY`].
    #[error("_meta.trogonai.promptHooks.wakeEveryMs must be 250..=3600000")]
    WakeEvery,
    /// A `wakeEveryMs` with no hook at the `wake` point to run.
    #[error("_meta.trogonai.promptHooks.wakeEveryMs needs a hook at the wake point")]
    WakeEveryWithoutWakeHook,
    /// A JSON pointer that does not start with `/`.
    #[error("_meta.trogonai.promptHooks{path} must be a JSON pointer starting with '/'")]
    Pointer {
        /// Where under `promptHooks` the pointer sits.
        path: String,
    },
    /// An argument template names a variable this contract does not define.
    #[error(
        "_meta.trogonai.promptHooks{path}: unknown variable ${{{name}}}; expected session_id, turn_id, prompt_id or hook_point"
    )]
    UnknownVariable {
        /// Where under `promptHooks` the template sits.
        path: String,
        /// The variable named.
        name: String,
    },
}

/// One configured hook: which tool, when, and how its result maps to text.
#[derive(Debug, Clone, PartialEq)]
pub struct PromptHook {
    /// The ACP `mcpServers[].name` the tool belongs to.
    pub server: String,
    /// The tool's own name on that server.
    pub tool: String,
    /// When the host calls it.
    pub points: Vec<HookPoint>,
    /// The tool arguments, with `${variable}` templates in string values.
    pub arguments: Map<String, Value>,
    /// How long one call may take before it counts as empty.
    pub timeout: Duration,
    /// Where the context sits in the tool's JSON result, when not the default.
    pub context_pointer: Option<String>,
    /// Where an identity for de-duplication sits in the tool's JSON result;
    /// without one the context text itself is the identity.
    pub dedupe_pointer: Option<String>,
}

impl PromptHook {
    /// Whether this hook runs at `point`.
    #[must_use]
    pub fn runs_at(&self, point: HookPoint) -> bool {
        self.points.contains(&point)
    }
}

/// A session's prompt-hook configuration.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PromptHookConfig {
    /// The hooks, in the order they run at a shared point.
    pub hooks: Vec<PromptHook>,
    /// How often the host runs the `wake` hooks of an idle session by
    /// itself; `None` leaves waking to the client.
    pub wake_every: Option<Duration>,
}

impl PromptHookConfig {
    /// Reads `_meta.trogonai.promptHooks`; `None` when the client sent none.
    ///
    /// # Errors
    ///
    /// Returns [`PromptHookConfigError`] when the option is present but not a
    /// valid configuration. Unknown members are refused, so a misspelt point
    /// or pointer fails at `session/new` rather than silently never firing.
    pub fn from_params(params: Option<&Value>) -> Result<Option<Self>, PromptHookConfigError> {
        let Some(value) = crate::wire::trogonai::meta_field(params, PROMPT_HOOKS_FIELD) else {
            return Ok(None);
        };
        Self::parse(value).map(Some)
    }

    fn parse(value: &Value) -> Result<Self, PromptHookConfigError> {
        let root = object(value, "")?;
        known_members(root, "", &["hooks", "wakeEveryMs"])?;
        let hooks = match root.get("hooks") {
            None => Vec::new(),
            Some(hooks) => {
                let hooks = hooks.as_array().ok_or_else(|| wrong(".hooks", "an array"))?;
                if hooks.len() > MAX_HOOKS {
                    return Err(PromptHookConfigError::TooMany);
                }
                hooks
                    .iter()
                    .enumerate()
                    .map(|(index, hook)| parse_hook(hook, &format!(".hooks[{index}]")))
                    .collect::<Result<_, _>>()?
            }
        };
        let wake_every = root
            .get("wakeEveryMs")
            .map(|value| {
                value
                    .as_u64()
                    .map(Duration::from_millis)
                    .filter(|every| (MIN_WAKE_EVERY..=MAX_WAKE_EVERY).contains(every))
                    .ok_or(PromptHookConfigError::WakeEvery)
            })
            .transpose()?;
        let config = Self { hooks, wake_every };
        if config.wake_every.is_some() && !config.runs_at(HookPoint::Wake) {
            return Err(PromptHookConfigError::WakeEveryWithoutWakeHook);
        }
        Ok(config)
    }

    /// Whether any hook runs at `point`.
    #[must_use]
    pub fn runs_at(&self, point: HookPoint) -> bool {
        self.hooks.iter().any(|hook| hook.runs_at(point))
    }

    /// Whether the model must not see `tool` on `server`: every hook tool is
    /// the host's to call.
    #[must_use]
    pub fn hides(&self, server: &str, tool: &str) -> bool {
        self.hooks.iter().any(|hook| hook.server == server && hook.tool == tool)
    }
}

fn wrong(path: &str, expected: &'static str) -> PromptHookConfigError {
    PromptHookConfigError::WrongType {
        path: path.to_owned(),
        expected,
    }
}

fn object<'value>(value: &'value Value, path: &str) -> Result<&'value Map<String, Value>, PromptHookConfigError> {
    value.as_object().ok_or_else(|| wrong(path, "an object"))
}

fn known_members(map: &Map<String, Value>, path: &str, known: &[&str]) -> Result<(), PromptHookConfigError> {
    match map.keys().find(|key| !known.contains(&key.as_str())) {
        Some(key) => Err(PromptHookConfigError::Unknown {
            path: format!("{path}.{key}"),
        }),
        None => Ok(()),
    }
}

fn required_string(map: &Map<String, Value>, path: &str, key: &str) -> Result<String, PromptHookConfigError> {
    match map.get(key) {
        None => Err(PromptHookConfigError::Missing {
            path: format!("{path}.{key}"),
        }),
        Some(Value::String(text)) if !text.is_empty() => Ok(text.clone()),
        Some(Value::String(_)) => Err(PromptHookConfigError::Missing {
            path: format!("{path}.{key}"),
        }),
        Some(_) => Err(wrong(&format!("{path}.{key}"), "a string")),
    }
}

fn pointer(map: &Map<String, Value>, path: &str, key: &str) -> Result<Option<String>, PromptHookConfigError> {
    match map.get(key) {
        None => Ok(None),
        Some(Value::String(text)) if text.starts_with('/') => Ok(Some(text.clone())),
        Some(_) => Err(PromptHookConfigError::Pointer {
            path: format!("{path}.{key}"),
        }),
    }
}

fn parse_hook(value: &Value, path: &str) -> Result<PromptHook, PromptHookConfigError> {
    let hook = object(value, path)?;
    known_members(
        hook,
        path,
        &[
            "server",
            "tool",
            "points",
            "arguments",
            "timeoutMs",
            "contextPointer",
            "dedupePointer",
        ],
    )?;
    let server = required_string(hook, path, "server")?;
    let tool = required_string(hook, path, "tool")?;
    let points_path = format!("{path}.points");
    let points = hook
        .get("points")
        .ok_or_else(|| PromptHookConfigError::Missing {
            path: points_path.clone(),
        })?
        .as_array()
        .ok_or_else(|| wrong(&points_path, "an array of point names"))?;
    if points.is_empty() {
        return Err(PromptHookConfigError::Missing { path: points_path });
    }
    let points = points
        .iter()
        .map(|point| {
            let name = point
                .as_str()
                .ok_or_else(|| wrong(&points_path, "an array of point names"))?;
            HookPoint::parse(name).ok_or_else(|| PromptHookConfigError::UnknownPoint {
                path: points_path.clone(),
                name: name.to_owned(),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let arguments = match hook.get("arguments") {
        None => Map::new(),
        Some(arguments) => object(arguments, &format!("{path}.arguments"))?.clone(),
    };
    check_templates(&Value::Object(arguments.clone()), &format!("{path}.arguments"))?;
    let timeout = match hook.get("timeoutMs") {
        None => DEFAULT_TIMEOUT,
        Some(value) => value
            .as_u64()
            .map(Duration::from_millis)
            .filter(|timeout| !timeout.is_zero() && *timeout <= MAX_TIMEOUT)
            .ok_or_else(|| PromptHookConfigError::Timeout { path: path.to_owned() })?,
    };
    Ok(PromptHook {
        server,
        tool,
        points,
        arguments,
        timeout,
        context_pointer: pointer(hook, path, "contextPointer")?,
        dedupe_pointer: pointer(hook, path, "dedupePointer")?,
    })
}

/// Values a hook's argument templates may name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookVariables<'a> {
    /// The ACP session id.
    pub session_id: &'a str,
    /// The turn the call belongs to; empty for a wake between turns.
    pub turn_id: Option<u64>,
    /// An id unique to this one hook call within the session.
    pub prompt_id: &'a str,
    /// The point being run.
    pub point: HookPoint,
}

impl HookVariables<'_> {
    fn value(&self, name: &str) -> Option<String> {
        match name {
            "session_id" => Some(self.session_id.to_owned()),
            "turn_id" => Some(self.turn_id.map(|turn| turn.to_string()).unwrap_or_default()),
            "prompt_id" => Some(self.prompt_id.to_owned()),
            "hook_point" => Some(self.point.name().to_owned()),
            _ => None,
        }
    }
}

/// Each `${name}` in `text`, with the byte range it spans.
fn placeholders(text: &str) -> impl Iterator<Item = (std::ops::Range<usize>, &str)> {
    let mut from = 0;
    std::iter::from_fn(move || {
        let start = from + text[from..].find("${")?;
        let end = start + 2 + text[start + 2..].find('}')?;
        from = end + 1;
        Some((start..end + 1, &text[start + 2..end]))
    })
}

fn check_templates(value: &Value, path: &str) -> Result<(), PromptHookConfigError> {
    match value {
        Value::String(text) => match placeholders(text).find(|(_, name)| !VARIABLES.contains(name)) {
            Some((_, name)) => Err(PromptHookConfigError::UnknownVariable {
                path: path.to_owned(),
                name: name.to_owned(),
            }),
            None => Ok(()),
        },
        Value::Array(items) => items.iter().try_for_each(|item| check_templates(item, path)),
        Value::Object(map) => map
            .iter()
            .try_for_each(|(key, item)| check_templates(item, &format!("{path}.{key}"))),
        Value::Null | Value::Bool(_) | Value::Number(_) => Ok(()),
    }
}

/// `arguments` with every `${variable}` in its string values substituted.
#[must_use]
pub fn render_arguments(arguments: &Map<String, Value>, variables: &HookVariables<'_>) -> Value {
    fn render(value: &Value, variables: &HookVariables<'_>) -> Value {
        match value {
            Value::String(text) => {
                let mut out = String::with_capacity(text.len());
                let mut last = 0;
                for (range, name) in placeholders(text) {
                    out.push_str(&text[last..range.start]);
                    out.push_str(&variables.value(name).unwrap_or_default());
                    last = range.end;
                }
                out.push_str(&text[last..]);
                Value::String(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(|v| render(v, variables)).collect()),
            Value::Object(map) => Value::Object(render_map(map, variables)),
            other => other.clone(),
        }
    }
    fn render_map(map: &Map<String, Value>, variables: &HookVariables<'_>) -> Map<String, Value> {
        map.iter()
            .map(|(key, item)| (key.clone(), render(item, variables)))
            .collect()
    }
    Value::Object(render_map(arguments, variables))
}

/// The parts of one MCP tool result a hook maps from.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct HookToolResult {
    /// The result's text content items, joined with newlines.
    pub text: String,
    /// The result's `structuredContent`, when it carried one.
    pub structured: Option<Value>,
}

impl HookToolResult {
    /// A result with only text content.
    #[cfg(test)]
    #[must_use]
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            structured: None,
        }
    }

    /// Reads the envelope the MCP runtime hands a caller,
    /// `{"server":..,"tool":..,"result":{"content":[..],"structuredContent":..}}`.
    #[must_use]
    pub fn from_envelope(model_output: &str) -> Option<Self> {
        let envelope = serde_json::from_str::<Value>(model_output).ok()?;
        let result = envelope.get("result")?;
        let text = result
            .get("content")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|item| item.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|item| item.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n");
        Some(Self {
            text,
            structured: result.get("structuredContent").cloned(),
        })
    }
}

/// What one hook call's result maps to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappedContext {
    /// The text to inject.
    pub text: String,
    /// The identity it is de-duplicated under.
    pub key: ContentHash,
}

/// Maps one successful tool result to the context it injects.
///
/// The result's document is its `structuredContent`, or else its text parsed
/// as JSON. With `contextPointer` the context is the value at that pointer in
/// the document (a string as is, any other JSON value compact). Without one,
/// a document carrying Claude Code's `hookSpecificOutput.additionalContext`
/// yields that string, and any other result yields its whole text. Blank
/// context maps to `None`. The de-duplication identity is the value at
/// `dedupePointer` when one is configured and present, else the context.
#[must_use]
pub fn map_result(hook: &PromptHook, result: &HookToolResult) -> Option<MappedContext> {
    let parsed;
    let document = match &result.structured {
        Some(structured) => Some(structured),
        None => {
            parsed = serde_json::from_str::<Value>(&result.text).ok();
            parsed.as_ref()
        }
    };
    let context = match (&hook.context_pointer, document) {
        (Some(pointer), Some(document)) => document.pointer(pointer).and_then(as_context)?,
        (Some(_), None) => return None,
        (None, Some(document)) => match document.pointer(HOOK_OUTPUT_CONTEXT) {
            Some(found) => as_context(found)?,
            None => result.text.clone(),
        },
        (None, None) => result.text.clone(),
    };
    let context = context.trim();
    if context.is_empty() {
        return None;
    }
    let text = trogonai_harness_text::boundary::prefix_by_bytes(context, MAX_CONTEXT_BYTES).to_owned();
    let key = hook
        .dedupe_pointer
        .as_deref()
        .zip(document)
        .and_then(|(pointer, document)| document.pointer(pointer))
        .map_or_else(
            || ContentHash::of(text.as_bytes()),
            |identity| ContentHash::of(identity.to_string().as_bytes()),
        );
    Some(MappedContext { text, key })
}

fn as_context(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

/// The published names of the session's hook tools, which the model must not
/// see or call.
#[must_use]
pub fn hidden_tool_names(session: &crate::active_session::ActiveSessionState) -> Vec<String> {
    let hooks = session.prompt_hooks.borrow();
    let Some(hooks) = hooks.as_ref() else {
        return Vec::new();
    };
    let facts = session.mcp.facts();
    let Some(catalog) = facts.catalog.as_ref() else {
        return Vec::new();
    };
    hooks
        .config()
        .hooks
        .iter()
        .filter_map(|hook| catalog.published_name(&hook.server, &hook.tool))
        .map(str::to_owned)
        .collect()
}

/// Session state the hooks share across turns.
#[derive(Debug)]
pub struct PromptHooks {
    config: PromptHookConfig,
    state: RefCell<HookState>,
}

#[derive(Debug, Default)]
struct HookState {
    calls: u64,
    delivered: Vec<Remembered>,
    pending: VecDeque<String>,
    stop_continued_turn: Option<u64>,
}

#[derive(Debug, Default)]
struct Remembered {
    keys: HashSet<ContentHash>,
    order: VecDeque<ContentHash>,
}

impl Remembered {
    fn insert(&mut self, key: ContentHash) -> bool {
        if !self.keys.insert(key) {
            return false;
        }
        self.order.push_back(key);
        if self.order.len() > MAX_REMEMBERED
            && let Some(oldest) = self.order.pop_front()
        {
            self.keys.remove(&oldest);
        }
        true
    }
}

impl PromptHooks {
    /// State for a session configured with `config`.
    #[must_use]
    pub fn new(config: PromptHookConfig) -> Rc<Self> {
        let delivered = config.hooks.iter().map(|_| Remembered::default()).collect();
        Rc::new(Self {
            config,
            state: RefCell::new(HookState {
                delivered,
                ..HookState::default()
            }),
        })
    }

    /// The configuration.
    #[must_use]
    pub const fn config(&self) -> &PromptHookConfig {
        &self.config
    }

    /// Whether any hook runs at `point`.
    #[must_use]
    pub fn runs_at(&self, point: HookPoint) -> bool {
        self.config.runs_at(point)
    }

    /// The hooks that run at `point`, by index.
    pub fn at(&self, point: HookPoint) -> impl Iterator<Item = (usize, &PromptHook)> {
        self.config
            .hooks
            .iter()
            .enumerate()
            .filter(move |(_, hook)| hook.runs_at(point))
    }

    /// A prompt id no other call in this session has used.
    #[must_use]
    pub fn next_prompt_id(&self, turn_id: Option<u64>, point: HookPoint) -> String {
        let mut state = self.state.borrow_mut();
        state.calls += 1;
        match turn_id {
            Some(turn) => format!("t{turn}-{}-{}", point.name(), state.calls),
            None => format!("{}-{}", point.name(), state.calls),
        }
    }

    /// Records `context` as delivered by hook `index`; `false` when the same
    /// identity was delivered before and must not be injected again.
    pub fn first_delivery(&self, index: usize, context: &MappedContext) -> bool {
        self.state
            .borrow_mut()
            .delivered
            .get_mut(index)
            .is_some_and(|remembered| remembered.insert(context.key))
    }

    /// Holds context a wake found until the next turn starts.
    pub fn hold(&self, text: String) {
        let mut state = self.state.borrow_mut();
        if state.pending.len() == MAX_PENDING {
            state.pending.pop_front();
        }
        state.pending.push_back(text);
    }

    /// Context a wake found that no turn has carried yet.
    pub fn take_held(&self) -> Vec<String> {
        self.state.borrow_mut().pending.drain(..).collect()
    }

    /// Whether a wake left context for the next turn.
    #[must_use]
    pub fn has_held(&self) -> bool {
        !self.state.borrow().pending.is_empty()
    }

    /// Whether `turn_id` already took its one stop continuation.
    #[must_use]
    pub fn stop_continued(&self, turn_id: u64) -> bool {
        self.state.borrow().stop_continued_turn == Some(turn_id)
    }

    /// Spends the one stop continuation `turn_id` may take.
    pub fn mark_stop_continued(&self, turn_id: u64) {
        self.state.borrow_mut().stop_continued_turn = Some(turn_id);
    }
}

#[cfg(test)]
mod tests;
