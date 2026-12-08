//! Naming a call in one line, for a person watching or being asked.
//!
//! Every label passes through [`TerminalSafe`] or [`clipped_label`] on the way
//! out. A command line is text somebody else wrote, a label is drawn into a
//! terminal, and a label that carries an escape sequence writes wherever it
//! likes on the screen, including over the question it was drawn beside.

use std::fmt::Write as _;
use std::sync::Arc;

use serde_json::Value;
use trogonai_harness_contracts::mutation::is_mutation_tool;
use trogonai_harness_contracts::{LabelArgKind, Tool};
use trogonai_harness_text::{TerminalSafe, clipped_label};
use trogonai_harness_types::{ResolvedDisplayTarget, ToolCall, ToolName, WebFetchProgress, WebSearchProgress};

use crate::Registry;
use crate::command_policy::{command_risk_note_for, command_safer_alternative_for};
use crate::compatibility::AmbiguousCompatibilityError;
use crate::subagent_label::{SubagentActionState, format_subagent_plain_action};

mod constants;
use constants::{DEFAULT_SEARCH_QUERY, MAX_RUN_COMMAND_ACTIVITY_SOURCE_BYTES, WRITE_CANNOT_FAIL};
pub use constants::{MAX_RUN_COMMAND_ACTIVITY_BYTES, MAX_RUN_COMMAND_REFLOW_BYTES};

/// Whether a name is one of the provider-run searches the runtime does not register.
///
/// The provider executes these itself, so there is no tool to ask how to
/// describe them, and the call still has to be named while it runs.
#[must_use]
pub fn is_provider_search_alias(name: &str) -> bool {
    matches!(name, "exa_search" | "perplexity_search" | "parallel_search")
}

/// What a `run_command` call is doing, and who could do it instead.
pub struct RunCommandActivity<'a> {
    /// The command, collapsed onto one line and made safe to draw.
    pub detail: String,
    /// The registered tool that claims this command line, if one does.
    pub compatibility_tool: Option<&'a Arc<dyn Tool>>,
}

impl std::fmt::Debug for RunCommandActivity<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunCommandActivity")
            .field("detail", &self.detail)
            .field(
                "compatibility_tool",
                &self.compatibility_tool.map(|tool| tool.spec().name.clone()),
            )
            .finish()
    }
}

/// Everything naming one call needs beyond the call itself.
///
/// The workspace root and the display path are borrowed rather than owned: naming a call
/// happens on every frame a surface draws, and the answer is thrown away as soon as it is
/// drawn.
#[derive(Debug, Clone, Copy)]
pub struct ActionInput<'a> {
    registry: &'a Registry,
    call: &'a ToolCall,
    workspace_root: &'a str,
    file_display_path: Option<&'a str>,
    dynamic_mcp_tool_available: bool,
    resolved_skill_name: Option<&'a str>,
}

impl<'a> ActionInput<'a> {
    /// Names a call with nothing else known about it.
    #[must_use]
    pub const fn new(registry: &'a Registry, call: &'a ToolCall) -> Self {
        Self {
            registry,
            call,
            workspace_root: "",
            file_display_path: None,
            dynamic_mcp_tool_available: false,
            resolved_skill_name: None,
        }
    }

    /// The root a command line may abbreviate to `.`.
    #[must_use]
    pub const fn in_workspace(mut self, root: &'a str) -> Self {
        self.workspace_root = root;
        self
    }

    /// The path to show for a change to a file, in place of the tool's default.
    #[must_use]
    pub const fn showing_file(mut self, path: &'a str) -> Self {
        self.file_display_path = Some(path);
        self
    }

    /// Says the name belongs to an MCP tool this session can currently reach.
    #[must_use]
    pub const fn as_available_mcp_tool(mut self) -> Self {
        self.dynamic_mcp_tool_available = true;
        self
    }

    /// Names the call with the canonical skill chosen during preparation.
    #[must_use]
    pub const fn with_resolved_skill_name(mut self, name: &'a str) -> Self {
        self.resolved_skill_name = Some(name);
        self
    }

    /// Borrows the prepared skill's name when the presentation reads labels
    /// from `name`.
    #[must_use]
    pub fn resolved_skill_name<'name>(
        presentation: &trogonai_harness_contracts::CallPresentation,
        resolved_skill_name: Option<&'name str>,
    ) -> Option<&'name str> {
        if presentation.label_arg_kind != LabelArgKind::Name {
            return None;
        }
        resolved_skill_name
    }

    /// The line a surface shows while the call runs.
    ///
    /// Arguments that do not parse leave the call named after its tool rather than unnamed: a
    /// call too malformed to run is still one somebody watched fail.
    pub fn plain_label(&self) -> Result<String, AmbiguousCompatibilityError> {
        let call = self.call;
        let name = call.name.as_str();

        if self.registry.get(&call.name).is_some()
            && let Some(line) = format_subagent_plain_action(call, SubagentActionState::Active)
        {
            return Ok(line);
        }

        if is_mutation_tool(name) {
            let Some(tool) = self.registry.get(&call.name) else {
                return Ok(working_on(name));
            };
            let presentation = tool.presentation();
            let path = self.file_display_path.unwrap_or(&presentation.label_arg_default);
            return Ok(format!("{} {path}", presentation.action_label));
        }

        if let Some(activity) = self.registry.run_command_activity(self.workspace_root, call)? {
            let action_label = activity.compatibility_tool.map_or_else(
                || "Running".to_owned(),
                |tool| tool.presentation().action_label.into_owned(),
            );
            return Ok(format!("{action_label} {}", activity.detail));
        }

        let Some(tool) = self.registry.get(&call.name) else {
            if is_provider_search_alias(name) {
                let Some(arguments) = parsed_arguments(call) else {
                    return Ok(format!("Searching {DEFAULT_SEARCH_QUERY}"));
                };
                return Ok(format!("Searching {}", web_search_detail(&arguments)));
            }
            if self.dynamic_mcp_tool_available {
                return Ok(format!("MCP: {name}"));
            }
            return Ok(working_on(name));
        };

        let Some(arguments) = parsed_arguments(call) else {
            return Ok(working_on(name));
        };
        let presentation = tool.presentation_for(&arguments);
        if let Some(value) = copy_rename_label(name, &arguments) {
            return Ok(format!("{} {value}", presentation.action_label));
        }
        let value = call
            .resolved_display_target
            .as_ref()
            .map(ResolvedDisplayTarget::as_str)
            .or(self.file_display_path)
            .or_else(|| Self::resolved_skill_name(&presentation, self.resolved_skill_name));
        let value = value
            .map(str::to_owned)
            .unwrap_or_else(|| presentation.label(&arguments).to_owned());
        Ok(format!("{} {value}", presentation.action_label))
    }
}

impl Registry {
    /// Whether a name is an MCP tool this session advertises but does not own.
    ///
    /// A registered name is never dynamic however it was advertised, so a tool the runtime runs itself
    /// cannot be described as one somebody else supplied.
    #[must_use]
    pub fn names_dynamic_mcp_tool(&self, name: &ToolName, advertised: &[ToolName]) -> bool {
        self.get(name).is_none() && advertised.contains(name)
    }

    /// What a captured command call is doing, when the call is one.
    ///
    /// [`None`] means the call does not run a command, which is not the same as a command with
    /// nothing to say.
    pub fn run_command_activity(
        &self,
        workspace_root: &str,
        call: &ToolCall,
    ) -> Result<Option<RunCommandActivity<'_>>, AmbiguousCompatibilityError> {
        let Some(arguments) = parsed_arguments(call) else {
            return Ok(None);
        };
        if !self.is_captured_command_call(call, &arguments) {
            return Ok(None);
        }
        let Some(command) = string_argument(&arguments, "command") else {
            return Ok(None);
        };
        let Some(detail) = format_run_command_detail_bounded(command, workspace_root, MAX_RUN_COMMAND_ACTIVITY_BYTES)
        else {
            return Ok(None);
        };
        Ok(Some(RunCommandActivity {
            detail,
            compatibility_tool: self.compatible_tool(command)?.map(|matched| matched.tool()),
        }))
    }

    /// The completed label for a captured command call, when one applies.
    pub fn run_command_completed_action_label(
        &self,
        call: &ToolCall,
    ) -> Result<Option<String>, AmbiguousCompatibilityError> {
        let Some(arguments) = parsed_arguments(call) else {
            return Ok(None);
        };
        if !self.is_captured_command_call(call, &arguments) {
            return Ok(None);
        }
        let Some(command) = string_argument(&arguments, "command") else {
            return Ok(None);
        };
        if let Some(matched) = self.compatible_tool(command)? {
            return Ok(Some(matched.tool().presentation().completed_action_label.to_string()));
        }
        Ok(Some("Ran".to_owned()))
    }

    /// The completed label for a terminal-session call (interact, stop).
    ///
    /// A run that carries a command argument is not a session action, so this returns [`None`].
    #[must_use]
    pub fn terminal_session_completed_action_label(&self, call: &ToolCall) -> Option<String> {
        let presentation = self.presentation_for_call(call)?;
        if presentation.label_arg_kind != LabelArgKind::SessionId {
            return None;
        }
        Some(presentation.completed_action_label.into_owned())
    }

    /// Reflow-bound command text and completed-action label for a stored row.
    ///
    /// Captured runs take the `command` argument.
    pub fn stored_command_metadata(
        &self,
        workspace_root: &str,
        call: &ToolCall,
        session_reflow: Option<&str>,
    ) -> Result<Option<(String, String)>, AmbiguousCompatibilityError> {
        let Some(arguments) = parsed_arguments(call) else {
            return Ok(None);
        };
        if let Some(command) = string_argument(&arguments, "command") {
            let Some(display) =
                format_run_command_detail_bounded(command, workspace_root, MAX_RUN_COMMAND_REFLOW_BYTES)
            else {
                return Ok(None);
            };
            let Some(label) = self.run_command_completed_action_label(call)? else {
                return Ok(None);
            };
            return Ok(Some((display, label)));
        }
        let Some(label) = self.terminal_session_completed_action_label(call) else {
            return Ok(None);
        };
        let Some(display) = session_reflow else {
            return Ok(None);
        };
        Ok(Some((display.to_owned(), label)))
    }

    /// The line somebody is shown when asked to approve a call.
    ///
    /// A call whose arguments say nothing usable is named by its tool alone, because a label
    /// that guessed would be approving something other than what runs.
    pub fn permission_label(&self, call: &ToolCall) -> Result<String, AmbiguousCompatibilityError> {
        let name = call.name.as_str();
        let Some(arguments) = parsed_arguments(call) else {
            return Ok(name.to_owned());
        };

        if self.is_captured_command_call(call, &arguments) {
            let Some(command) = string_argument(&arguments, "command") else {
                return Ok(name.to_owned());
            };
            if let Some(matched) = self.compatible_tool(command)? {
                return Ok(format!("{} {command}", matched.name()));
            }
            return Ok(run_command_permission_label(command));
        }

        let Some(tool) = self.get(&call.name) else {
            return Ok(name.to_owned());
        };
        let presentation = tool.presentation();
        if is_mutation_tool(name) {
            return Ok(format!("{name} {}", presentation.label_arg_default));
        }
        if let Some(value) = copy_rename_label(name, &arguments) {
            return Ok(format!("{name} {value}"));
        }
        let Some(value) = presentation.label_value(&arguments) else {
            return Ok(name.to_owned());
        };

        if presentation.label_arg_kind != LabelArgKind::Command {
            return Ok(format!("{name} {value}"));
        }
        let suffix = command_approval_label_suffix(name, value);
        match string_argument(&arguments, "cwd") {
            Some(cwd) => Ok(format!("{name} {value} @ {cwd}{suffix}")),
            None => Ok(format!("{name} {value}{suffix}")),
        }
    }

    /// Whether this call spends the authority to run a command.
    ///
    /// Historical sessions keep the tool name they were recorded under, and a surface reading
    /// one back still has to name what it shows. Running it stays impossible, because no
    /// registry contains that tool any more.
    fn is_captured_command_call(&self, call: &ToolCall, arguments: &Value) -> bool {
        call.name.as_str() == "run_command"
            || self
                .get(&call.name)
                .is_some_and(|tool| tool.uses_command_authority(arguments))
    }
}

/// The label a command runs under when a person is asked to approve it.
///
/// The note is asked for under the shell tool's name whatever tool carried the call, because
/// the shape being warned about belongs to the command and not to whoever passed it along.
#[must_use]
pub fn run_command_permission_label(command: &str) -> String {
    let encoded = TerminalSafe::encode(command.as_bytes(), MAX_RUN_COMMAND_ACTIVITY_BYTES);
    format!(
        "shell.run {}{}",
        encoded.as_str(),
        command_approval_label_suffix("shell", command)
    )
}

/// What a web search is searching for, with the domains it was fenced to.
///
/// A registered web search tool composes its own label from this in
/// [`Tool::presentation_for`](trogonai_harness_contracts::Tool::presentation_for); it is public
/// because the provider-run aliases have no tool to ask.
#[must_use]
pub fn web_search_detail(arguments: &Value) -> String {
    let query = string_argument(arguments, "query").unwrap_or(DEFAULT_SEARCH_QUERY);
    let mut detail = clipped_label(query, 120).into_owned();
    append_domains(&mut detail, "allowed", arguments.get("allowed_domains"));
    append_domains(&mut detail, "blocked", arguments.get("blocked_domains"));
    detail
}

/// What a web search has got to, as one line.
#[must_use]
pub fn web_search_progress_label(progress: &WebSearchProgress) -> String {
    match progress {
        WebSearchProgress::QueryStarted(query) => {
            format!("Searching {}", clipped_label(query, 120))
        }
        WebSearchProgress::ResultsReceived { query, result_count } => {
            let plural = if *result_count == 1 { "" } else { "s" };
            format!("Found {result_count} result{plural} for {}", clipped_label(query, 120))
        }
    }
}

/// What a web fetch has got to, as one line.
#[must_use]
pub fn web_fetch_progress_label(progress: &WebFetchProgress) -> String {
    match progress {
        WebFetchProgress::Fetching(url) => format!("Fetching {}", clipped_label(url, 96)),
        WebFetchProgress::Converting(url) => format!("Converting {}", clipped_label(url, 96)),
    }
}

#[expect(clippy::expect_used, reason = "writing to a String cannot fail")]
fn append_domains(detail: &mut String, label: &str, value: Option<&Value>) {
    let Some(Value::Array(domains)) = value else {
        return;
    };
    if domains.is_empty() {
        return;
    }
    write!(detail, " | {label}: ").expect(WRITE_CANNOT_FAIL);
    let shown = domains.len().min(3);
    for (index, domain) in domains[..shown].iter().enumerate() {
        if index > 0 {
            detail.push_str(", ");
        }
        match domain.as_str() {
            Some(text) => detail.push_str(&clipped_label(text, 48)),
            None => detail.push('?'),
        }
    }
    if domains.len() > shown {
        write!(detail, " +{}", domains.len() - shown).expect(WRITE_CANNOT_FAIL);
    }
}

fn command_approval_label_suffix(tool_name: &str, command: &str) -> String {
    if tool_name != "run_command" && tool_name != "terminal" && tool_name != "shell" {
        return String::new();
    }
    let risk = command_risk_note_for(command).map(strip_note_prefix);
    let safer = command_safer_alternative_for(command);
    match (risk, safer) {
        (Some(note), Some(alternative)) => format!(" (risk: {note}; {alternative})"),
        (Some(note), None) => format!(" (risk: {note})"),
        (None, Some(alternative)) => format!(" ({alternative})"),
        (None, None) => String::new(),
    }
}

fn strip_note_prefix(note: &str) -> &str {
    note.strip_prefix("note: ").unwrap_or(note)
}

fn copy_rename_label(tool_name: &str, arguments: &Value) -> Option<String> {
    let (from, to) = match tool_name {
        "copy_file" => ("source", "destination"),
        "rename_file" => ("old_path", "new_path"),
        _ => return None,
    };
    let before = string_argument(arguments, from)?;
    let after = string_argument(arguments, to)?;
    Some(format!("{before} -> {after}"))
}

/// Command detail bounded for a caller that needs more than an activity label.
///
/// Returns [`None`] when the command names an absolute path and no workspace root was given to
/// abbreviate it away.
#[must_use]
pub fn format_run_command_detail_bounded(
    command: &str,
    workspace_root: &str,
    max_encoded_bytes: usize,
) -> Option<String> {
    if max_encoded_bytes == 0 {
        return Some(String::new());
    }
    if workspace_root.is_empty() && contains_unresolved_absolute_path(command) {
        return None;
    }
    let effective_max = max_encoded_bytes.min(MAX_RUN_COMMAND_ACTIVITY_SOURCE_BYTES - 1);
    let projected = project_run_command_activity_source(command, workspace_root, effective_max.saturating_add(1));
    Some(TerminalSafe::encode(&projected, effective_max).into_string())
}

/// Formats a session launch command for replayed history.
///
/// Historical rows use the same 120-byte projection as a live terminal display target. When no
/// workspace root is available, an unresolved absolute path returns [`None`] so the caller can
/// fall back to the raw session id.
#[must_use]
pub fn format_historical_terminal_display_target(command: &str, workspace_root: &str) -> Option<String> {
    format_run_command_detail_bounded(command, workspace_root, MAX_RUN_COMMAND_ACTIVITY_BYTES)
}

/// A terminal session target, bounded and safe beside an activity label.
///
/// The command metadata is projected the same way a running command is, then encoded for the
/// terminal.
#[must_use]
pub fn format_terminal_display_target(workspace_root: &str, raw: &str) -> String {
    format_terminal_display_target_bounded(workspace_root, raw, MAX_RUN_COMMAND_ACTIVITY_BYTES)
}

/// Formats a session launch command at a caller-chosen encoded-byte bound.
///
/// The compact activity bound stays 120 bytes; the reflow bound keeps the command so group
/// projection can reclip to the live width.
#[must_use]
pub fn format_terminal_display_target_bounded(workspace_root: &str, raw: &str, max_encoded_bytes: usize) -> String {
    if max_encoded_bytes == 0 {
        return String::new();
    }
    let effective_max = max_encoded_bytes.min(MAX_RUN_COMMAND_ACTIVITY_SOURCE_BYTES - 1);
    let projected = project_run_command_activity_source(raw, workspace_root, effective_max.saturating_add(1));
    TerminalSafe::encode(&projected, effective_max).into_string()
}

/// The command as one line, with the workspace root written as `.`.
///
/// Bytes rather than text: a command may be longer than the projection and the cut lands
/// wherever the budget runs out, so the result can end mid-character. That is what
/// [`TerminalSafe`] is for, and it is why it takes bytes.
fn project_run_command_activity_source(command: &str, workspace_root: &str, capacity: usize) -> Vec<u8> {
    let command = strip_noop_current_directory_prefix(command);
    let mut root_end = workspace_root.len();
    while root_end > 1 && workspace_root.as_bytes()[root_end - 1] == b'/' {
        root_end -= 1;
    }
    let root = &workspace_root.as_bytes()[..root_end];
    let can_abbreviate = root.len() > 1 && root[0] == b'/';

    let command = command.as_bytes();
    let source_limit = command.len().min(MAX_RUN_COMMAND_ACTIVITY_SOURCE_BYTES);
    if capacity == 0 {
        return Vec::new();
    }
    let mut projected = Vec::with_capacity(capacity);
    let mut index = 0;
    let mut line_boundary_pending = false;

    while index < source_limit {
        let byte = command[index];
        if byte == b'\r' || byte == b'\n' {
            line_boundary_pending = true;
            index += 1;
            continue;
        }
        if line_boundary_pending && (byte == b' ' || byte == b'\t') {
            index += 1;
            continue;
        }
        if line_boundary_pending {
            line_boundary_pending = false;
            if !projected.is_empty() {
                projected.push(b' ');
                if projected.len() == capacity {
                    break;
                }
            }
        }

        if can_abbreviate && root.len() <= source_limit - index && workspace_root_matches_at(command, root, index) {
            projected.push(b'.');
            if projected.len() == capacity {
                break;
            }
            index += root.len();
            continue;
        }

        projected.push(byte);
        if projected.len() == capacity {
            break;
        }
        index += 1;
    }

    projected
}

/// Whether the workspace root sits at `index` as a whole path token.
///
/// A root that matched inside a longer path would abbreviate the wrong thing,
/// so the byte before has to be one that cannot continue a path, and the byte
/// after has to be a separator or the end of one.
fn workspace_root_matches_at(command: &[u8], workspace_root: &[u8], index: usize) -> bool {
    if !command[index..].starts_with(workspace_root) {
        return false;
    }
    if index > 0 && is_path_token_byte(command[index - 1]) {
        return false;
    }
    match command.get(index + workspace_root.len()) {
        None => true,
        Some(&next) => next == b'/' || !is_path_token_byte(next),
    }
}

const fn is_path_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'-' | b'.' | b'_' | b'~')
}

fn strip_noop_current_directory_prefix(command: &str) -> &str {
    const PREFIX: &str = "cd . &&";
    if !command.starts_with(PREFIX) {
        return command;
    }
    if command.len() != PREFIX.len() && !command.as_bytes()[PREFIX.len()].is_ascii_whitespace() {
        return command;
    }
    let remainder = command[PREFIX.len()..].trim_start_matches([' ', '\t', '\r', '\n']);
    if remainder.is_empty() { command } else { remainder }
}

fn contains_unresolved_absolute_path(command: &str) -> bool {
    for (index, byte) in command.bytes().enumerate() {
        if byte != b'/' || (index > 0 && is_path_token_byte(command.as_bytes()[index - 1])) {
            continue;
        }
        let suffix = &command[index..];
        if suffix.starts_with("/dev/null")
            && (suffix.len() == "/dev/null".len() || !is_path_token_byte(suffix.as_bytes()["/dev/null".len()]))
        {
            continue;
        }
        return true;
    }
    false
}

fn working_on(name: &str) -> String {
    format!("Working: {name}")
}

fn parsed_arguments(call: &ToolCall) -> Option<Value> {
    match serde_json::from_str::<Value>(&call.arguments_json) {
        Ok(value @ Value::Object(_)) => Some(value),
        _ => None,
    }
}

fn string_argument<'a>(arguments: &'a Value, name: &str) -> Option<&'a str> {
    arguments.get(name)?.as_str()
}
