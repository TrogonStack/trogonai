//! Which fields each `shell` action uses.

use std::collections::BTreeSet;

use serde_json::{Map, Value};
use trogonai_harness_contracts::failure::{FieldConflict, FieldCorrection};
use trogonai_harness_tooling::tool_args::is_null_placeholder_text;

use super::input::{Action, PUBLIC_FIELD_NAMES};

/// Which fields one action uses, and which of them it cannot do without.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldContract {
    /// The fields this action reads.
    pub allowed: &'static [&'static str],
    /// The fields it cannot be asked without.
    pub required: &'static [&'static str],
    /// Pairs of fields it will not take together.
    pub conflicts: &'static [(&'static str, &'static str)],
}

/// What one action does with the tool's fields.
#[must_use]
pub const fn contract(action: Action) -> FieldContract {
    match action {
        Action::Run => FieldContract {
            allowed: &[
                "action",
                "command",
                "cwd",
                "profile",
                "shell",
                "tty",
                "yield_time_ms",
                "timeout_ms",
                "reload",
            ],
            required: &["action", "command"],
            conflicts: &[("profile", "shell")],
        },
        Action::Interact => FieldContract {
            allowed: &["action", "session_id", "chars", "yield_time_ms"],
            required: &["action", "session_id"],
            conflicts: &[],
        },
        Action::Stop => FieldContract {
            allowed: &["action", "session_id", "force"],
            required: &["action", "session_id"],
            conflicts: &[],
        },
    }
}

/// Whether `name` is one of the tool's public fields.
#[must_use]
pub fn is_public_field(name: &str) -> bool {
    PUBLIC_FIELD_NAMES.contains(&name)
}

/// Drops fields the tool knows about that were sent as null or as the text `null`.
///
/// The shell schema advertises every field, so well-behaved calls name the ones they are not
/// using as null or as the literal text `"null"`. `action` is left alone: a null there is a
/// call with no action, which the correction path has to see.
pub fn elide_known_nulls(object: &mut Map<String, Value>) {
    for name in PUBLIC_FIELD_NAMES.iter().skip(1) {
        let Some(value) = object.get(*name) else {
            continue;
        };
        let remove = value.is_null() || value.as_str().is_some_and(is_null_placeholder_text);
        if remove {
            object.remove(*name);
        }
    }
}

/// The action a call that leaves out `action` means, when exactly one action
/// takes every field it sends and gets every field it requires.
///
/// Fields decode treats as absent, null or the text `null`, are ignored. A bare
/// `session_id` fits both interact and stop, so it names neither. A call that
/// names `action` at all, even as null, is left to decode and its correction.
#[must_use]
pub fn infer_action(object: &Map<String, Value>) -> Option<Action> {
    if object.contains_key("action") {
        return None;
    }
    let mut fitting = Action::ALL
        .into_iter()
        .filter(|action| fields_fit(object, contract(*action)));
    let found = fitting.next()?;
    fitting.next().is_none().then_some(found)
}

fn is_absent(value: &Value) -> bool {
    value.is_null() || value.as_str().is_some_and(is_null_placeholder_text)
}

fn fields_fit(object: &Map<String, Value>, contract: FieldContract) -> bool {
    object
        .iter()
        .all(|(name, value)| is_absent(value) || contract.allowed.contains(&name.as_str()))
        && contract
            .required
            .iter()
            .filter(|name| **name != "action")
            .all(|name| object.get(*name).is_some_and(|value| !is_absent(value)))
}

/// What is wrong with the fields of one call, when anything is.
#[must_use]
pub fn correction(action: Action, object: &Map<String, Value>) -> Option<FieldCorrection> {
    let contract = contract(action);
    let invalid_fields: BTreeSet<String> = object
        .keys()
        .filter(|name| !contract.allowed.contains(&name.as_str()))
        .cloned()
        .collect();

    let missing_fields: Vec<String> = contract
        .required
        .iter()
        .filter(|name| !object.contains_key(**name))
        .map(|name| (*name).to_owned())
        .collect();

    let conflicts: Vec<FieldConflict> = contract
        .conflicts
        .iter()
        .filter(|(first, second)| object.contains_key(*first) && object.contains_key(*second))
        .map(|(first, second)| FieldConflict::new(*first, *second))
        .collect();

    if invalid_fields.is_empty() && missing_fields.is_empty() && conflicts.is_empty() {
        return None;
    }
    Some(FieldCorrection {
        action: action.label().to_owned(),
        invalid_fields: invalid_fields.into_iter().collect(),
        missing_fields,
        allowed_fields: contract.allowed.iter().map(|name| (*name).to_owned()).collect(),
        conflicts,
    })
}

#[cfg(test)]
mod tests;
