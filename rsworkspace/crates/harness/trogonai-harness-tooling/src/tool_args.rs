//! Reading the arguments a model wrote for a tool call.
//!
//! A required value is the exception, because a call that omits one is a call
//! the tool cannot run at all, and the caller has to be told rather than handed
//! a default.

use serde_json::{Map, Value};

/// Whether a string is the literal text `null`, possibly surrounded by ASCII whitespace.
///
/// Schemas that require every field tell the model to send null for fields its selected action
/// does not use, and models routinely serialize that null as the literal text `"null"`.
#[must_use]
pub fn is_null_placeholder_text(text: &str) -> bool {
    text.trim_matches(|c| matches!(c, ' ' | '\t' | '\r' | '\n'))
        .eq_ignore_ascii_case("null")
}

/// The arguments were not something a tool could read values out of.
///
/// One error for both causes, because a caller does the same thing with either: it tells the
/// model the call was not usable.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid tool arguments")]
pub struct InvalidToolArgumentsError;
/// Former name of [`InvalidToolArgumentsError`].
pub type InvalidToolArguments = InvalidToolArgumentsError;

/// The named values one tool call carries.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ToolArguments(Map<String, Value>);

impl ToolArguments {
    /// Reads the arguments of a call.
    ///
    /// Anything that is not a JSON object is refused, including a valid array and a valid
    /// string: a tool call names its values, and a document with no names has none to give.
    pub fn parse(arguments_json: &str) -> Result<Self, InvalidToolArgumentsError> {
        let parsed: Value = serde_json::from_str(arguments_json).map_err(|_| InvalidToolArgumentsError)?;
        match parsed {
            Value::Object(fields) => Ok(Self(fields)),
            _ => Err(InvalidToolArgumentsError),
        }
    }

    /// The values, for a caller that needs the whole object.
    #[must_use]
    pub const fn fields(&self) -> &Map<String, Value> {
        &self.0
    }

    /// A string the call had to say.
    pub fn required_string(&self, name: &str) -> Result<&str, InvalidToolArgumentsError> {
        self.optional_string(name).ok_or(InvalidToolArgumentsError)
    }

    /// A string the call may have said.
    #[must_use]
    pub fn optional_string(&self, name: &str) -> Option<&str> {
        self.0.get(name)?.as_str()
    }

    /// A flag the call may have set.
    #[must_use]
    pub fn optional_bool(&self, name: &str) -> Option<bool> {
        self.0.get(name)?.as_bool()
    }

    /// A whole number the call may have given.
    ///
    /// A number written with a fraction is not a whole number, so `1.25` is read the same way
    /// as a missing value.
    #[must_use]
    pub fn optional_integer(&self, name: &str) -> Option<i64> {
        let value = self.0.get(name)?;
        if value.is_f64() {
            return None;
        }
        value.as_i64()
    }

    /// Turns a composite field the model sent as text back into JSON.
    pub fn normalize_composite_object_value(&self, value: &mut Value) -> Result<(), InvalidToolArgumentsError> {
        if let Value::String(text) = value {
            let decoded: Value = serde_json::from_str(text).map_err(|_| InvalidToolArgumentsError)?;
            if !decoded.is_object() {
                return Err(InvalidToolArgumentsError);
            }
            *value = decoded;
        }
        Ok(())
    }

    /// An optional string from a schema whose unused fields arrive as nulls.
    ///
    /// Textual null placeholders read as absent instead of as a value.
    #[must_use]
    pub fn nullable_placeholder_string(&self, name: &str) -> Option<&str> {
        let text = self.optional_string(name)?;
        if is_null_placeholder_text(text) {
            None
        } else {
            Some(text)
        }
    }
}

impl From<Map<String, Value>> for ToolArguments {
    fn from(fields: Map<String, Value>) -> Self {
        Self(fields)
    }
}

#[cfg(test)]
mod tests;
