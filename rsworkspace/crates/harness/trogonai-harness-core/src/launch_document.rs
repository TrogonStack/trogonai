//! JSON encoding of a terminal launch for component hosts.
//!
//! A WebAssembly host parses the interactive launch grammar natively and hands
//! the terminal component the result through `terminal-lifecycle.initialize`'s
//! `configuration` bytes. This module is the one place both sides agree on the
//! shape of those bytes, so the guest never re-implements argument parsing.
//!
//! The document carries the [`AppliedInteractiveLaunch`] modifiers and, apart
//! from them, the model named for this launch (`--model` natively), which the
//! application does not hold in its launch record either.

use std::path::PathBuf;

use serde_json::{Map, Value};
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_types::ModelId;

use crate::app::{AppliedInteractiveLaunch, LaunchResumeTarget};
use crate::constants::{
    LAUNCH_DOCUMENT_ADDITIONAL_DIRECTORIES as ADDITIONAL_DIRECTORIES, LAUNCH_DOCUMENT_MODEL as MODEL,
    LAUNCH_DOCUMENT_PERMISSION_MODE as PERMISSION_MODE, LAUNCH_DOCUMENT_RECORD as RECORD,
    LAUNCH_DOCUMENT_RESUME as RESUME, LAUNCH_DOCUMENT_RESUME_ID as RESUME_ID,
    LAUNCH_DOCUMENT_SAVED_DIRECTORIES_SUPPRESSED as SAVED_DIRECTORIES_SUPPRESSED,
    LAUNCH_DOCUMENT_UPGRADE_RELAUNCH as UPGRADE_RELAUNCH,
};

/// Why launch document bytes were refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum LaunchDocumentError {
    /// The bytes were not a JSON object.
    #[error("launch document must be a JSON object")]
    NotAnObject,
    /// A field carried a value of the wrong shape.
    #[error("launch document field `{0}` has the wrong shape")]
    InvalidField(String),
    /// A field the terminal does not understand was present.
    #[error("launch document field `{0}` is not recognized")]
    UnknownField(String),
}

/// What a host hands the terminal component at launch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchDocument {
    /// The launch modifiers the application applies.
    pub launch: AppliedInteractiveLaunch,
    /// The model named for this launch, ahead of whatever was persisted.
    pub model: Option<ModelId>,
    /// The permission mode named for this launch, ahead of whatever was persisted.
    pub permission_mode: Option<PermissionMode>,
}

/// Serializes a launch for the terminal component's `configuration` bytes.
#[must_use]
pub fn encode(document: &LaunchDocument) -> Vec<u8> {
    let LaunchDocument {
        launch,
        model,
        permission_mode,
    } = document;
    let mut document = Map::new();
    if let Some(model) = model {
        document.insert(MODEL.to_owned(), Value::String(model.as_str().to_owned()));
    }
    if let Some(permission_mode) = permission_mode {
        document.insert(
            PERMISSION_MODE.to_owned(),
            Value::String(permission_mode.label().to_owned()),
        );
    }
    if let Some(resume) = &launch.requested_resume {
        let resume = match resume {
            LaunchResumeTarget::Pick => Value::String("pick".to_owned()),
            LaunchResumeTarget::Last => Value::String("last".to_owned()),
            LaunchResumeTarget::Id(id) => {
                let mut target = Map::new();
                target.insert(RESUME_ID.to_owned(), Value::String(id.clone()));
                Value::Object(target)
            }
        };
        document.insert(RESUME.to_owned(), resume);
    }
    if launch.upgrade_relaunch {
        document.insert(UPGRADE_RELAUNCH.to_owned(), Value::Bool(true));
    }
    if launch.record_requested {
        document.insert(RECORD.to_owned(), Value::Bool(true));
    }
    if !launch.additional_directories.is_empty() {
        let directories = launch
            .additional_directories
            .iter()
            .map(|directory| Value::String(directory.to_string_lossy().into_owned()))
            .collect();
        document.insert(ADDITIONAL_DIRECTORIES.to_owned(), Value::Array(directories));
    }
    if launch.saved_directories_suppressed {
        document.insert(SAVED_DIRECTORIES_SUPPRESSED.to_owned(), Value::Bool(true));
    }
    serde_json::to_vec(&Value::Object(document)).expect("a launch document is plain JSON")
}

/// Parses `configuration` bytes produced by [`encode`].
///
/// Every field is optional and defaults to the value
/// [`LaunchDocument::default`] carries. Fields the terminal does not
/// understand are refused so a misspelled key cannot silently launch a
/// different session than the host intended.
///
/// # Errors
///
/// Returns [`LaunchDocumentError`] when the bytes are not a JSON object, a
/// field has the wrong shape, or a field is unknown.
pub fn decode(bytes: &[u8]) -> Result<LaunchDocument, LaunchDocumentError> {
    let Ok(Value::Object(document)) = serde_json::from_slice::<Value>(bytes) else {
        return Err(LaunchDocumentError::NotAnObject);
    };
    let mut model = None;
    let mut permission_mode = None;
    let mut launch = AppliedInteractiveLaunch::default();
    for (key, value) in document {
        match key.as_str() {
            MODEL => model = Some(model_id(&key, &value)?),
            PERMISSION_MODE => permission_mode = Some(permission_mode_value(&key, &value)?),
            RESUME => launch.requested_resume = Some(resume_target(&value)?),
            UPGRADE_RELAUNCH => launch.upgrade_relaunch = boolean(&key, &value)?,
            RECORD => launch.record_requested = boolean(&key, &value)?,
            ADDITIONAL_DIRECTORIES => launch.additional_directories = directories(&key, &value)?,
            SAVED_DIRECTORIES_SUPPRESSED => {
                launch.saved_directories_suppressed = boolean(&key, &value)?;
            }
            _ => return Err(LaunchDocumentError::UnknownField(key)),
        }
    }
    Ok(LaunchDocument {
        launch,
        model,
        permission_mode,
    })
}

fn model_id(key: &str, value: &Value) -> Result<ModelId, LaunchDocumentError> {
    let invalid = || LaunchDocumentError::InvalidField(key.to_owned());
    let model = value.as_str().ok_or_else(invalid)?;
    ModelId::new(model.trim()).map_err(|_| invalid())
}

fn permission_mode_value(key: &str, value: &Value) -> Result<PermissionMode, LaunchDocumentError> {
    let invalid = || LaunchDocumentError::InvalidField(key.to_owned());
    let mode = value.as_str().ok_or_else(invalid)?;
    PermissionMode::parse(mode).ok_or_else(invalid)
}

fn resume_target(value: &Value) -> Result<LaunchResumeTarget, LaunchDocumentError> {
    let invalid = || LaunchDocumentError::InvalidField(RESUME.to_owned());
    match value {
        Value::String(target) if target == "pick" => Ok(LaunchResumeTarget::Pick),
        Value::String(target) if target == "last" => Ok(LaunchResumeTarget::Last),
        Value::Object(fields) => {
            let mut fields = fields.iter();
            match (fields.next(), fields.next()) {
                (Some((key, Value::String(id))), None) if key == RESUME_ID && !id.is_empty() => {
                    Ok(LaunchResumeTarget::Id(id.clone()))
                }
                _ => Err(invalid()),
            }
        }
        _ => Err(invalid()),
    }
}

fn boolean(key: &str, value: &Value) -> Result<bool, LaunchDocumentError> {
    value
        .as_bool()
        .ok_or_else(|| LaunchDocumentError::InvalidField(key.to_owned()))
}

fn directories(key: &str, value: &Value) -> Result<Vec<PathBuf>, LaunchDocumentError> {
    let invalid = || LaunchDocumentError::InvalidField(key.to_owned());
    value
        .as_array()
        .ok_or_else(invalid)?
        .iter()
        .map(|entry| match entry.as_str() {
            Some(path) if !path.is_empty() => Ok(PathBuf::from(path)),
            _ => Err(invalid()),
        })
        .collect()
}

#[cfg(test)]
#[path = "launch_document_tests.rs"]
mod tests;
