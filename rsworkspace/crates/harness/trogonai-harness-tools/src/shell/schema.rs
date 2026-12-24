//! What the shell tool advertises.

use trogonai_harness_contracts::schema::{Fields, JsonType, ObjectSchema, Property, PropertyValue};
use trogonai_harness_terminal::limits::{MAX_COMMAND_BYTES, MAX_WRITE_BYTES};
use trogonai_harness_tooling::managed_execution_contract::{
    DEFAULT_WAIT_CEILING_MS, DEFAULT_YIELD_TIME_MS, MAX_WAIT_CEILING_MS,
};

use super::fields::ShellSurface;
use super::input::{Action, Key};

mod constants;
use constants::ACTION_DESCRIPTION;
pub use constants::{DESCRIPTION, SESSION_DESCRIPTION};

fn text(name: &str) -> Property {
    Property::new(name, PropertyValue::of(JsonType::String))
}

fn integer(name: &str) -> Property {
    Property::new(name, PropertyValue::of(JsonType::Integer))
}

fn boolean(name: &str) -> Property {
    Property::new(name, PropertyValue::of(JsonType::Boolean))
}

fn at_least(name: &str, smallest: u64) -> Property {
    Property {
        minimum: Some(smallest),
        ..integer(name)
    }
}

fn at_most(name: &str, largest: u64) -> Property {
    Property {
        maximum: Some(largest),
        ..integer(name)
    }
}

/// What `shell` advertises: running, observing and stopping, without the fields only
/// `shell_session` takes.
fn properties() -> Vec<Property> {
    vec![
        Property::new(
            "action",
            PropertyValue::one_of(JsonType::String, Action::ALL.map(Action::label)),
        )
        .described(ACTION_DESCRIPTION),
        Property {
            max_length: Some(MAX_COMMAND_BYTES),
            ..text("command")
        }
        .described("run: the command to execute once."),
        text("cwd").described("run: working directory; defaults to the workspace."),
        at_most("yield_time_ms", u64::from(MAX_WAIT_CEILING_MS)).described(format!(
            "run: ms to wait before returning (default {DEFAULT_YIELD_TIME_MS}); interact: ms to wait for output (default {DEFAULT_WAIT_CEILING_MS}). If still running, interact again; never rerun it."
        )),
        at_least("timeout_ms", 1).described(
            "run: a deadline in ms, only when the user asks for one.",
        ),
        text("session_id").described("interact and stop: the handle run returned."),
        boolean("force").described("stop: terminate immediately when true."),
    ]
}

/// What `shell_session` advertises: what `shell` cannot do, plus the wait and stop its calls use,
/// with short text of its own.
fn session_properties() -> Vec<Property> {
    vec![
        Property::new(
            "action",
            PropertyValue::one_of(
                JsonType::String,
                ShellSurface::Session.actions().iter().map(|action| action.label()),
            ),
        ),
        Property {
            max_length: Some(MAX_COMMAND_BYTES),
            ..text("command")
        }
        .described("run: the command."),
        text("cwd").described("run: working directory."),
        boolean("tty").described("run: true for a terminal."),
        text("session_id").described("interact and stop: the handle from run."),
        Property {
            max_length: Some(MAX_WRITE_BYTES),
            ..text("chars")
        }
        .described("interact: text to type, such as \"ledger\\n\"."),
        Property::new(
            "keys",
            PropertyValue::ListOf {
                json_type: JsonType::String,
                enum_values: Key::ALL.map(|key| key.label().to_owned()).to_vec(),
            },
        )
        .described("interact: keys to press in order, after chars, such as [\"down\",\"down\",\"enter\"]."),
        // Left untyped, models send it as a string, which the decoder refuses (#2788).
        at_most("yield_time_ms", u64::from(MAX_WAIT_CEILING_MS))
            .described("run and interact: ms to wait for output before returning."),
        boolean("force").described("stop: true ends it even while busy."),
    ]
}

fn flat(properties: Vec<Property>) -> ObjectSchema {
    ObjectSchema::Fields(Fields {
        required: vec!["action".to_owned()],
        properties,
        additional_properties: Some(false),
        ..Fields::default()
    })
}

/// The schema the model reads for one call to the tool offering `surface`:
/// every field at the top level, each description naming the action it belongs to.
///
/// [`super::fields::contract_for`] owns which action accepts which field.
#[must_use]
pub fn input_schema_for(surface: ShellSurface) -> ObjectSchema {
    match surface {
        ShellSurface::Session => flat(session_properties()),
        ShellSurface::Shell => flat(properties()),
    }
}

/// The schema the model reads for one `shell` call: run, observe and stop,
/// without the fields only `shell_session` takes.
#[must_use]
pub fn input_schema() -> ObjectSchema {
    input_schema_for(ShellSurface::Shell)
}

/// The schema the model reads for one `shell_session` call: a TTY run and typed input.
#[must_use]
pub fn session_input_schema() -> ObjectSchema {
    input_schema_for(ShellSurface::Session)
}

/// The schema exec-only ask turns advertise when child capability is absent.
///
/// Without a terminal to keep open there is nothing for the interactive fields
/// to do, so this is `shell`'s own schema.
#[must_use]
pub fn process_input_schema() -> ObjectSchema {
    input_schema()
}

/// What the tool offering `surface` tells the model it is for.
#[must_use]
pub const fn description_for(surface: ShellSurface) -> &'static str {
    match surface {
        ShellSurface::Shell => DESCRIPTION,
        ShellSurface::Session => SESSION_DESCRIPTION,
    }
}

#[cfg(test)]
mod tests;
