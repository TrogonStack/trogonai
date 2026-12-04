//! Configuration admission and output, independent of native profile opening.

mod constants;

use std::rc::Rc;

use crate::json_object::{object, to_json};
use serde_json::Value;
use trogonai_harness_config::settings_registry::{
    ConfigScope, ConfigSettingError, ConfigSettingMutation, SettingDescriptor,
};
use trogonai_harness_types::OutputFormat;

use super::parse::{RunResult, WriteFn};
pub(crate) use constants::USAGE;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ReadScope {
    #[default]
    Resolved,
    Global,
    Workspace,
    Project,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Operation {
    List,
    Get(&'static SettingDescriptor),
    Set(ConfigSettingMutation),
    Unset(ConfigSettingMutation),
    Schema,
    Help,
}

/// One parsed `trogonai-agent config` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub(crate) operation: Operation,
    pub(crate) scope: ReadScope,
    pub(crate) format: OutputFormat,
}

/// Why `trogonai-agent config` arguments could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ArgsError {
    /// An option the command does not know.
    #[error("unknown configuration option {0:?}")]
    Option(String),
    /// A setting key that is unknown or owned by a dedicated command.
    #[error(
        "setting {0:?} is unknown or controlled by a dedicated command; use config schema for keys and owner remedies"
    )]
    Key(String),
    /// A value the setting does not admit.
    #[error("setting {key:?}: {cause}; use config schema for admitted values")]
    Value {
        /// The setting key.
        key: String,
        /// Why the value was refused.
        cause: ConfigSettingError,
    },
    /// A write was asked for outside the global scope.
    #[error("configuration writes require --global; project/workspace settings are read-only here")]
    WriteScope,
    /// The arguments do not match the command's usage.
    #[error("{USAGE}")]
    Shape,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum CommandError {
    #[error(transparent)]
    Usage(#[from] ArgsError),
    #[error("settings store refused this operation; inspect the file before retrying")]
    Store(#[from] trogonai_harness_config::StoreError),
    #[error("the settings file could not be read")]
    Read(#[from] trogonai_harness_host::FsError),
    #[error("the settings layer is not valid bounded JSON")]
    InvalidLayer,
    #[error(transparent)]
    Profile(#[from] trogonai_harness_host::InvalidProfileRootError),
    #[error("the selected profile path could not be opened safely")]
    OpenProfile(#[from] trogonai_harness_host_native::OpenDirError),
    #[error("set HOME or TROGONAI_AGENT_HOME before changing profile settings")]
    NoProfile,
    #[error("{0} does not name an admitted preference value")]
    InvalidEnvironment(&'static str),
    #[error("configuration access is unavailable in this host")]
    Unavailable,
}

impl CommandError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_) | Self::Profile(_) | Self::NoProfile => 2,
            _ => 1,
        }
    }
}

pub(crate) type CommandFn = Rc<dyn Fn(Request) -> Result<Value, CommandError>>;

/// Parses `trogonai-agent config` arguments into a request.
pub fn parse(args: &[String]) -> Result<Request, ArgsError> {
    let mut scope = ReadScope::Resolved;
    let mut format = OutputFormat::Text;
    let mut words = Vec::new();
    for arg in args {
        match arg.as_str() {
            "--json" => format = OutputFormat::Json,
            "--global" => scope = ReadScope::Global,
            "--workspace" => scope = ReadScope::Workspace,
            "--project" => scope = ReadScope::Project,
            "--help" | "-h" => {
                return Ok(Request {
                    operation: Operation::Help,
                    scope,
                    format,
                });
            }
            value if value.starts_with('-') => return Err(ArgsError::Option(value.to_owned())),
            _ => words.push(arg.as_str()),
        }
    }
    let operation = match words.as_slice() {
        [] | ["list"] => Operation::List,
        ["schema"] => Operation::Schema,
        ["get", key] => Operation::Get(lookup(key)?),
        ["set", key, value] => {
            if matches!(scope, ReadScope::Project | ReadScope::Workspace) {
                return Err(ArgsError::WriteScope);
            }
            Operation::Set(
                ConfigSettingMutation::set(key, value, ConfigScope::Profile).map_err(|cause| ArgsError::Value {
                    key: (*key).to_owned(),
                    cause,
                })?,
            )
        }
        ["unset", key] => {
            if matches!(scope, ReadScope::Project | ReadScope::Workspace) {
                return Err(ArgsError::WriteScope);
            }
            Operation::Unset(
                ConfigSettingMutation::unset(key, ConfigScope::Profile).map_err(|cause| ArgsError::Value {
                    key: (*key).to_owned(),
                    cause,
                })?,
            )
        }
        _ => return Err(ArgsError::Shape),
    };
    Ok(Request {
        operation,
        scope,
        format,
    })
}

fn lookup(key: &str) -> Result<&'static SettingDescriptor, ArgsError> {
    SettingDescriptor::find(key).ok_or_else(|| ArgsError::Key(key.to_owned()))
}

pub(crate) fn dispatch(args: &[String], handler: Option<&CommandFn>, stdout: &WriteFn, stderr: &WriteFn) -> RunResult {
    let json_output = args.iter().any(|arg| arg == "--json");
    let request = match parse(args) {
        Ok(request) => request,
        Err(error) => return write_error(CommandError::Usage(error), json_output, stdout, stderr),
    };
    if request.operation == Operation::Help {
        return if stdout(&format!("{USAGE}\n")).is_ok() {
            RunResult::HandledSuccess
        } else {
            RunResult::HandledFailure
        };
    }
    if request.operation == Operation::Schema {
        let scope = if request.scope == ReadScope::Project {
            ConfigScope::Project
        } else {
            ConfigScope::Profile
        };
        let schema = trogonai_harness_config::settings_registry::settings_schema(scope);
        return if stdout(&format!("{schema}\n")).is_ok() {
            RunResult::HandledSuccess
        } else {
            RunResult::HandledFailure
        };
    }
    let response = match handler
        .ok_or(CommandError::Unavailable)
        .and_then(|handler| handler(request.clone()))
    {
        Ok(response) => response,
        Err(error) => {
            return write_error(error, request.format == OutputFormat::Json, stdout, stderr);
        }
    };
    let rendered = if request.format == OutputFormat::Json {
        format!("{response}\n")
    } else {
        render_text(&response, &request.operation)
    };
    if stdout(&rendered).is_ok() {
        RunResult::HandledSuccess
    } else {
        RunResult::HandledFailure
    }
}

fn write_error(error: CommandError, json_output: bool, stdout: &WriteFn, stderr: &WriteFn) -> RunResult {
    let code = error.exit_code();
    let message = trogonai_harness_text::terminal_link::safe_text(&error.to_string());
    if json_output {
        let _ = stdout(&format!(
            "{}\n",
            object([
                ("kind", Value::from("error")),
                ("error", Value::from("config_error")),
                ("message", to_json(&message)),
                ("exit_code", to_json(&code))
            ])
        ));
    } else {
        let _ = stderr(&format!("trogonai-agent config: {message}\n"));
    }
    RunResult::HandledExit(code)
}

fn render_text(response: &Value, operation: &Operation) -> String {
    if matches!(operation, Operation::Set(_) | Operation::Unset(_)) {
        return format!(
            "{} {}\n",
            response["action"].as_str().unwrap_or("changed"),
            response["key"].as_str().unwrap_or_default()
        );
    }
    let mut text = String::new();
    if let Some(entries) = response["entries"].as_array() {
        for entry in entries {
            let value = trogonai_harness_text::terminal_link::safe_text(
                &entry["value"]
                    .as_str()
                    .map_or_else(|| entry["value"].to_string(), str::to_owned),
            );
            if matches!(operation, Operation::Get(_)) {
                text.push_str(&value);
            } else {
                text.push_str(&format!(
                    "{}={} [{}]",
                    entry["key"].as_str().unwrap_or_default(),
                    value,
                    entry["origin"].as_str().unwrap_or("unset")
                ));
            }
            text.push('\n');
        }
    }
    text
}

#[cfg(test)]
mod tests;
