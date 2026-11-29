//! What the shell tool advertises.

use trogonai_harness_contracts::schema::{Fields, JsonType, ObjectSchema, Property, PropertyValue};
use trogonai_harness_terminal::limits::{MAX_COMMAND_BYTES, MAX_WRITE_BYTES};
use trogonai_harness_tooling::managed_execution_contract::MAX_WAIT_CEILING_MS;

use super::input::Action;

mod constants;
use constants::ACTION_DESCRIPTION;
pub use constants::DESCRIPTION;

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

fn object(name: &str, schema: ObjectSchema) -> Property {
    Property::new(name, PropertyValue::Object(schema))
}

fn shell_executable_schema() -> ObjectSchema {
    ObjectSchema::Fields(Fields {
        properties: vec![
            Property::new("kind", PropertyValue::one_of(JsonType::String, ["executable"])),
            text("path").described("Absolute path to Bash or zsh."),
            boolean("clean_start").described("Skip startup files when true."),
        ],
        required: vec!["kind".to_owned(), "path".to_owned()],
        additional_properties: Some(false),
        ..Fields::default()
    })
}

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
        .described("run: shell command to execute exactly once."),
        text("cwd").described("run: working directory; defaults to the workspace."),
        Property::new(
            "profile",
            PropertyValue::one_of(JsonType::String, ["clean", "user"]),
        )
        .described("run: defaults to user; clean skips user startup files. Mutually exclusive with shell."),
        object("shell", shell_executable_schema()).described(
            "run with tty=true only: the shell for an interactive terminal. Ordinary commands already run in the user's shell, so omit it for them. Mutually exclusive with profile.",
        ),
        boolean("tty").described(
            "run: use a persistent TTY when interactive input or human attachment is required. Defaults to false.",
        ),
        at_most("yield_time_ms", u64::from(MAX_WAIT_CEILING_MS)).described(
            "run: initial observation window of 0-30000 ms, defaults to 30000; use 0 to return the owned running handle immediately. interact: wait before yielding output, defaults to 5000. Empty observations wait 5000-300000 ms; shorter values are raised to 5000. If the process remains running, interact with the same session_id again; never rerun it.",
        ),
        at_least("timeout_ms", 1).described(
            "run: set only when the user explicitly requests a finite deadline. Omit for commands intended to remain running, receive input, continue across turns, or be stopped later.",
        ),
        boolean("reload").described(
            "run: reload the user's startup files before this command, for example after installing a tool or editing a file they source. Edits to the startup files themselves are picked up automatically.",
        ),
        text("session_id").described("interact and stop: owned execution handle returned by run."),
        Property {
            max_length: Some(MAX_WRITE_BYTES),
            ..text("chars")
        }
        .described(
            "interact: exact characters to send to tty=true work before observing it. Omit or send an empty string to only observe. Non-empty input caps yield_time_ms at 30000 and keeps shorter waits. Press Enter with a newline character and send control characters such as Ctrl-C (U+0003) as the characters themselves; a backslash followed by n is sent as those two characters.",
        ),
        boolean("force").described("stop: use immediate force termination when true. Defaults to false."),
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

/// The schema the model reads for one `shell` call: every field at the top
/// level, each description naming the action it belongs to.
///
/// [`super::fields::contract`] owns which action accepts which field.
#[must_use]
pub fn input_schema() -> ObjectSchema {
    flat(properties())
}

/// The schema exec-only ask turns advertise when child capability is absent.
///
/// Without a terminal to keep open, `shell`, `tty`, `reload` and `chars` are
/// dropped.
#[must_use]
pub fn process_input_schema() -> ObjectSchema {
    const OMITTED: [&str; 4] = ["shell", "tty", "reload", "chars"];
    flat(
        properties()
            .into_iter()
            .filter(|property| !OMITTED.contains(&property.name.as_str()))
            .collect(),
    )
}

#[cfg(test)]
mod tests;
