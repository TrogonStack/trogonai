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
        .described("run: the command to execute once."),
        text("cwd").described("run: working directory; defaults to the workspace."),
        Property::new(
            "profile",
            PropertyValue::one_of(JsonType::String, ["clean", "user"]),
        )
        .described("run: user (default) or clean, which skips startup files. Not with shell."),
        object("shell", shell_executable_schema()).described(
            "run with tty=true only: the shell for an interactive terminal; omit it otherwise. Not with profile.",
        ),
        boolean("tty").described(
            "run: a persistent TTY, only for interactive programs.",
        ),
        at_most("yield_time_ms", u64::from(MAX_WAIT_CEILING_MS)).described(
            "run: how long to wait before returning, 0-30000 ms (default 30000). interact: how long to wait for output (default 5000). If the command is still running, interact again; never rerun it.",
        ),
        at_least("timeout_ms", 1).described(
            "run: a deadline in ms, only when the user asks for one.",
        ),
        boolean("reload").described(
            "run: reload the user's startup files first, for example after installing a tool.",
        ),
        text("session_id").described("interact and stop: the handle run returned."),
        Property {
            max_length: Some(MAX_WRITE_BYTES),
            ..text("chars")
        }
        .described(
            "interact: exact characters to send to tty=true work; omit to only observe. Send Enter as a newline character and Ctrl-C as U+0003; a backslash and n are sent as two characters.",
        ),
        boolean("force").described("stop: terminate immediately when true."),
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
