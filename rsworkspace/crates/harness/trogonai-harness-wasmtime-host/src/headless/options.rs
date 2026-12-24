//! The flags only the `headless` world takes.
//!
//! Capability and store flags stay with the runner's shared parser; this
//! reads the output format, the run's permission rules, its deadline and
//! the prompt, the same way `trogonai-agent ask` does.

use std::io::Read as _;
use std::path::Path;
use std::time::Duration;

use serde_json::Value;
use trogonai_harness_contracts::{PermissionAction, PermissionMode};
use trogonai_harness_permissions::PermissionRule;

use crate::json_object::object;

mod constants;
use constants::PERMISSIONS_FILE_BYTE_LIMIT;

/// What stdout carries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OutputFormat {
    /// The assistant's text as it arrives.
    #[default]
    Text,
    /// One result object when the run ends.
    Json,
    /// One event envelope per line, then the result object.
    StreamJson,
}

impl OutputFormat {
    /// Whether the run ends with a result object on stdout.
    #[must_use]
    pub const fn writes_result(self) -> bool {
        matches!(self, Self::Json | Self::StreamJson)
    }

    /// The format `--output-format` names, if `name` is one.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "text" => Some(Self::Text),
            "json" => Some(Self::Json),
            "stream-json" => Some(Self::StreamJson),
            _ => None,
        }
    }
}

/// The output format a run asked for, read leniently before [`split`] is, so
/// even a flag error is reported in the shape the caller will parse.
#[must_use]
pub fn requested_format(arguments: &[String]) -> OutputFormat {
    let mut format = OutputFormat::Text;
    let mut arguments = arguments.iter().take_while(|argument| *argument != "--");
    while let Some(argument) = arguments.next() {
        let name = match argument.as_str() {
            "--json" => Some("json"),
            "--output-format" => arguments.next().map(String::as_str),
            other => other.strip_prefix("--output-format="),
        };
        // An explicit `text` never downgrades a JSON format seen elsewhere:
        // a caller that asked for JSON anywhere is parsing stdout.
        match name.and_then(OutputFormat::from_name) {
            Some(named) if named.writes_result() => format = named,
            _ => {}
        }
    }
    format
}

/// A flag the `headless` world cannot use.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct UsageError(pub String);

fn usage(message: impl Into<String>) -> UsageError {
    UsageError(message.into())
}

/// The headless flags, with everything else left for the shared parser.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct HeadlessFlags {
    /// What stdout carries.
    pub output: OutputFormat,
    /// The run's rules, in the order given; the last matching rule wins.
    pub rules: Vec<PermissionRule>,
    /// How long the whole run may take.
    pub max_duration: Option<Duration>,
    /// The prompt after `--`, if one was given there.
    pub prompt: Option<String>,
}

/// Splits the headless flags out of `arguments`, returning them and the rest
/// in their original order.
///
/// # Errors
/// Returns [`UsageError`] for a malformed rule, an unreadable permissions
/// file, a zero or non-numeric `--max-duration`, an unknown output format,
/// a flag given twice that may appear once, or `--session`.
pub fn split(arguments: impl IntoIterator<Item = String>) -> Result<(HeadlessFlags, Vec<String>), UsageError> {
    let mut flags = HeadlessFlags::default();
    let mut output = None;
    let mut rest = Vec::new();
    let mut arguments = arguments.into_iter();
    while let Some(argument) = arguments.next() {
        let (name, inline) = match argument.split_once('=') {
            Some((name, value)) if name.starts_with("--") => (name.to_owned(), Some(value.to_owned())),
            _ => (argument.clone(), None),
        };
        let mut value = |flag: &str| {
            inline
                .clone()
                .or_else(|| arguments.next())
                .ok_or_else(|| usage(format!("{flag} requires a value")))
        };
        match name.as_str() {
            "--" => {
                let prompt = arguments.by_ref().collect::<Vec<_>>().join(" ");
                flags.prompt = Some(prompt);
            }
            "--json" | "--output-format" => {
                let format = if name == "--json" {
                    OutputFormat::Json
                } else {
                    let name = value("--output-format")?;
                    OutputFormat::from_name(&name).ok_or_else(|| {
                        usage(format!(
                            "unknown output format {name:?}; expected text, json or stream-json"
                        ))
                    })?
                };
                if output.is_some_and(|earlier| earlier != format) {
                    return Err(usage("--json and --output-format disagree"));
                }
                output = Some(format);
            }
            "--allow" => flags
                .rules
                .push(inline_rule(&value("--allow")?, PermissionAction::Allow)?),
            "--deny" => flags
                .rules
                .push(inline_rule(&value("--deny")?, PermissionAction::Deny)?),
            "--permissions-file" => {
                let path = value("--permissions-file")?;
                flags.rules.extend(read_permissions_file(Path::new(&path))?);
            }
            "--max-duration" => {
                if flags.max_duration.is_some() {
                    return Err(usage("--max-duration may only be given once"));
                }
                let raw = value("--max-duration")?;
                let seconds = raw
                    .parse::<u64>()
                    .ok()
                    .filter(|seconds| *seconds > 0)
                    .ok_or_else(|| usage("--max-duration takes a whole number of seconds, at least 1"))?;
                flags.max_duration = Some(Duration::from_secs(seconds));
            }
            // Reopening needs a durable journal the host granted for that
            // session, and this runner grants none, so the flag is named and
            // refused here rather than failing inside the guest.
            "--session" => {
                return Err(usage(
                    "--session is not supported: the headless world cannot reopen a stored session yet",
                ));
            }
            _ => rest.push(argument),
        }
    }
    flags.output = output.unwrap_or_default();
    Ok((flags, rest))
}

/// `permission[:pattern]`, the same syntax as `ask --allow`: the split is at
/// the first `:`, and a bare permission covers every target.
fn inline_rule(raw: &str, action: PermissionAction) -> Result<PermissionRule, UsageError> {
    let (permission, pattern) = match raw.split_once(':') {
        Some((permission, pattern)) => (permission.trim(), pattern.trim()),
        None => (raw.trim(), "*"),
    };
    if permission.is_empty() || pattern.is_empty() {
        return Err(usage(format!(
            "{raw:?} is not a rule; expected permission or permission:pattern"
        )));
    }
    Ok(PermissionRule::new(permission, pattern, action))
}

/// Reads a permissions file through the settings parser, as `ask` does, so
/// the two can never disagree on what a file means.
fn read_permissions_file(path: &Path) -> Result<Vec<PermissionRule>, UsageError> {
    let unreadable = || usage(format!("cannot read the permissions file {}", path.display()));
    let file = std::fs::File::open(path).map_err(|_| unreadable())?;
    let mut bytes = Vec::new();
    file.take(PERMISSIONS_FILE_BYTE_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| unreadable())?;
    if bytes.len() as u64 > PERMISSIONS_FILE_BYTE_LIMIT {
        return Err(unreadable());
    }
    let invalid = || usage(format!("{} does not hold permission rules", path.display()));
    let permission: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let settings = trogonai_harness_config::SettingsReader::new(trogonai_harness_config::SettingsLayer::Profile)
        .read(&permission_settings(permission))
        .map_err(|_| invalid())?;
    Ok(settings
        .permission_rules
        .map(|rules| rules.rules().to_vec())
        .unwrap_or_default())
}

/// The settings document holding only the permission rules read from a file.
fn permission_settings(permission: Value) -> Value {
    object([("permission", permission)])
}

/// The configuration the guest opens its session with: the runner's
/// `--configuration` document with the run's rules added as
/// `permissionRules`, and the model it names.
///
/// # Errors
/// Returns [`UsageError`] when the document is not a JSON object, or when it
/// already carries `permissionRules` and rules were also given as flags.
#[expect(
    clippy::expect_used,
    reason = "a JSON value built from strings and maps always serializes"
)]
pub fn session_configuration(
    configuration: Option<&[u8]>,
    rules: &[PermissionRule],
) -> Result<(Option<Vec<u8>>, String), UsageError> {
    let mut document = match configuration {
        Some(bytes) => match serde_json::from_slice::<Value>(bytes) {
            Ok(Value::Object(document)) => document,
            _ => return Err(usage("--configuration must be a JSON object")),
        },
        None => serde_json::Map::new(),
    };
    let model = document
        .get("defaultModel")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if !rules.is_empty() {
        if document.contains_key("permissionRules") {
            return Err(usage(
                "give permission rules either as flags or in --configuration, not both",
            ));
        }
        document.insert(
            "permissionRules".to_owned(),
            serde_json::to_value(rules).expect("rules serialize"),
        );
    }
    let bytes = (configuration.is_some() || !rules.is_empty())
        .then(|| serde_json::to_vec(&Value::Object(document)).expect("json serializes"));
    Ok((bytes, model))
}

/// `configuration` with `mode` added as `permissionMode`, so the guest
/// enforces the mode the host's profile saved rather than its own default.
///
/// A document that already names a mode keeps it: what the caller wrote in
/// `--configuration` is more specific than what the profile saved.
#[must_use]
#[expect(
    clippy::expect_used,
    reason = "a JSON value built from strings and maps always serializes"
)]
pub fn with_permission_mode(configuration: Option<Vec<u8>>, mode: PermissionMode) -> Vec<u8> {
    let mut document = configuration
        .as_deref()
        .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
        .and_then(|value| match value {
            Value::Object(document) => Some(document),
            _ => None,
        })
        .unwrap_or_default();
    document
        .entry("permissionMode")
        .or_insert_with(|| Value::String(mode.label().to_owned()));
    serde_json::to_vec(&Value::Object(document)).expect("json serializes")
}

#[cfg(test)]
mod tests;
