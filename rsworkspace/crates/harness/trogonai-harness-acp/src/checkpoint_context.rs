//! Informational checkpoint context, kept separate from restore authority.

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use trogonai_harness_contracts::ToolSpec;
use trogonai_harness_types::ModelId;

use crate::kernel_checkpoint::KernelCheckpointError;

/// The JSON body of a context. Field names are [`ContextField::name`]; the
/// order is the order the fields are written in.
#[derive(Serialize)]
struct ContextBody<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    producer: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_schema_digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model: Option<&'a str>,
}

/// The JSON body of a context comparison.
#[derive(Serialize)]
struct ComparisonBody {
    status: &'static str,
    changed: Vec<&'static str>,
    saved: Option<Value>,
    current: Value,
}

/// A context field and its wire bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextField {
    /// Producer identity, including its version.
    Producer,
    /// SHA-256 of the registered tool descriptors.
    ToolSchema,
    /// Selected model identity.
    Model,
}

impl ContextField {
    /// The field's JSON name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Producer => "producer",
            Self::ToolSchema => "tool_schema_digest",
            Self::Model => "model",
        }
    }

    /// Maximum UTF-8 bytes in the field's wire string.
    #[must_use]
    pub const fn max_bytes(self) -> usize {
        match self {
            Self::Producer => 128,
            Self::ToolSchema => 64,
            Self::Model => 256,
        }
    }

    fn identifier(self, text: &str) -> Result<(), KernelCheckpointError> {
        if text.len() > self.max_bytes() {
            return Err(KernelCheckpointError::TooLarge);
        }
        if text.is_empty()
            || !text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._:/@+-".contains(&byte))
        {
            return Err(KernelCheckpointError::Invalid);
        }
        Ok(())
    }
}

/// Bounded producer identity. This is a label, never a configuration blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointProducer(String);

impl CheckpointProducer {
    /// Validates a producer label.
    ///
    /// # Errors
    /// Returns an error for empty, oversized or non-identifier text.
    pub fn new(text: &str) -> Result<Self, KernelCheckpointError> {
        ContextField::Producer.identifier(text)?;
        Ok(Self(text.to_owned()))
    }
}

/// A model identity with checkpoint-specific bounds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointModel(ModelId);

impl CheckpointModel {
    /// Validates a model identity without consulting or changing its catalog.
    ///
    /// # Errors
    /// Returns an error for empty, oversized or non-identifier text.
    pub fn new(text: &str) -> Result<Self, KernelCheckpointError> {
        ContextField::Model.identifier(text)?;
        Ok(Self(ModelId::new(text).map_err(|_| KernelCheckpointError::Invalid)?))
    }
}

/// A fixed-size SHA-256 tool-schema fingerprint, never an authorization token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolSchemaDigest([u8; 32]);

impl ToolSchemaDigest {
    /// Fingerprints descriptors in name order, ignoring JSON object key order.
    ///
    /// # Errors
    /// Returns an error if a descriptor cannot be serialized.
    pub fn of_specs(mut specs: Vec<ToolSpec>) -> Result<Self, KernelCheckpointError> {
        specs.sort_by(|left, right| left.name.cmp(&right.name));
        let value = serde_json::to_value(specs).map_err(|_| KernelCheckpointError::Invalid)?;
        let bytes = serde_json::to_vec(&canonical(value)).map_err(|_| KernelCheckpointError::Invalid)?;
        Ok(Self(Sha256::digest(bytes).into()))
    }

    /// Parses the canonical lowercase hexadecimal digest.
    ///
    /// # Errors
    /// Returns an error for noncanonical or oversized digest text.
    pub fn from_hex(text: &str) -> Result<Self, KernelCheckpointError> {
        if text.len() > ContextField::ToolSchema.max_bytes() {
            return Err(KernelCheckpointError::TooLarge);
        }
        if text.len() != ContextField::ToolSchema.max_bytes()
            || !text
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(KernelCheckpointError::Invalid);
        }
        // The check above already refused uppercase, which the shared decoder
        // would accept: the digest is compared as text elsewhere.
        trogonai_harness_types::hex::decode_array::<32>(text)
            .map(Self)
            .ok_or(KernelCheckpointError::Invalid)
    }

    fn hex(self) -> String {
        trogonai_harness_types::hex::encode(&self.0)
    }
}

fn canonical(value: Value) -> Value {
    match value {
        Value::Object(object) => {
            let mut entries: Vec<_> = object.into_iter().collect();
            entries.sort_by(|left, right| left.0.cmp(&right.0));
            Value::Object(
                entries
                    .into_iter()
                    .map(|(key, value)| (key, canonical(value)))
                    .collect(),
            )
        }
        Value::Array(values) => Value::Array(values.into_iter().map(canonical).collect()),
        value => value,
    }
}

/// Optional context labels. No credentials, settings or grants are accepted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckpointContext {
    /// Producer identity, when known.
    pub producer: Option<CheckpointProducer>,
    /// Registered tool-schema fingerprint, when known.
    pub tool_schema_digest: Option<ToolSchemaDigest>,
    /// Selected model identity, when known.
    pub model: Option<CheckpointModel>,
}

impl CheckpointContext {
    /// Projects only the supported context labels to JSON.
    #[must_use]
    pub fn to_json(&self) -> Value {
        serde_json::to_value(ContextBody {
            producer: self.producer.as_ref().map(|producer| producer.0.as_str()),
            tool_schema_digest: self.tool_schema_digest.map(ToolSchemaDigest::hex),
            model: self.model.as_ref().map(|model| model.0.as_str()),
        })
        .unwrap_or_default()
    }

    /// Parses a strict context object, rejecting extra fields and null labels.
    ///
    /// # Errors
    /// Returns an error for malformed or oversized context fields.
    pub fn from_json(value: &Value) -> Result<Self, KernelCheckpointError> {
        let object = value.as_object().ok_or(KernelCheckpointError::Invalid)?;
        if object.keys().any(|key| {
            ![ContextField::Producer, ContextField::ToolSchema, ContextField::Model]
                .iter()
                .any(|field| field.name() == key)
        }) {
            return Err(KernelCheckpointError::Invalid);
        }
        let text = |field: ContextField| {
            object
                .get(field.name())
                .map(|value| value.as_str().ok_or(KernelCheckpointError::Invalid))
                .transpose()
        };
        Ok(Self {
            producer: text(ContextField::Producer)?.map(CheckpointProducer::new).transpose()?,
            tool_schema_digest: text(ContextField::ToolSchema)?
                .map(ToolSchemaDigest::from_hex)
                .transpose()?,
            model: text(ContextField::Model)?.map(CheckpointModel::new).transpose()?,
        })
    }

    /// Compares only fields known on both sides. The result grants no authority.
    #[must_use]
    pub fn compare(&self, current: &Self) -> ContextComparison {
        let mut compared = false;
        let mut changed = Vec::new();
        let comparisons = [
            (ContextField::Producer, compare_known(&self.producer, &current.producer)),
            (
                ContextField::ToolSchema,
                compare_known(&self.tool_schema_digest, &current.tool_schema_digest),
            ),
            (ContextField::Model, compare_known(&self.model, &current.model)),
        ];
        for (field, comparison) in comparisons {
            if let Some(matches) = comparison {
                compared = true;
                if !matches {
                    changed.push(field);
                }
            }
        }
        if !compared {
            ContextComparison::Unavailable
        } else if changed.is_empty() {
            ContextComparison::Match
        } else {
            ContextComparison::Mismatch(changed)
        }
    }
}

fn compare_known<T: PartialEq>(saved: &Option<T>, current: &Option<T>) -> Option<bool> {
    saved
        .as_ref()
        .zip(current.as_ref())
        .map(|(saved, current)| saved == current)
}

/// Informational comparison of checkpoint context against the current host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextComparison {
    /// Neither side supplied a comparable field.
    Unavailable,
    /// All comparable fields agreed.
    Match,
    /// These comparable fields changed. Restore is still permitted.
    Mismatch(Vec<ContextField>),
}

impl ContextComparison {
    /// A diagnostic JSON result, with no executable settings or grants.
    #[must_use]
    pub fn to_json(&self, saved: Option<&CheckpointContext>, current: &CheckpointContext) -> Value {
        let (status, changed) = match self {
            Self::Unavailable => ("unavailable", Vec::new()),
            Self::Match => ("match", Vec::new()),
            Self::Mismatch(fields) => ("mismatch", fields.iter().map(|field| field.name()).collect()),
        };
        serde_json::to_value(ComparisonBody {
            status,
            changed,
            saved: saved.map(CheckpointContext::to_json),
            current: current.to_json(),
        })
        .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests;
