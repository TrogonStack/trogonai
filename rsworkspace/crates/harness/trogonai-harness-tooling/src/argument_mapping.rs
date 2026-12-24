//! How a tool offered under argument names of its own reaches the arguments
//! of the tool it stands in for.
//!
//! A tool can be offered to the model in another shape than the one the code
//! behind it takes: `old_text` where the tool reads `old_string`, say. The
//! mapping turns a call in the offered shape into the tool's own, through the
//! [`Tool::canonical_arguments`] hook, so validation, the permission gate, and
//! the tool all see the spelling the tool was written for.
//!
//! [`Tool::canonical_arguments`]: trogonai_harness_contracts::Tool::canonical_arguments

use std::collections::BTreeSet;

use trogonai_harness_contracts::ToolError;

/// Why an [`ArgumentMapping`] cannot be built.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ArgumentMappingError {
    /// A rename would leave the argument as it was.
    #[error("argument `{0}` is renamed to itself")]
    RenamedToItself(String),
    /// A name is already part of another rename, which would make the
    /// mapping depend on the order its renames run in.
    #[error("argument `{0}` is already part of another rename")]
    RenamedTwice(String),
    /// A default would fill an argument the mapping renames away.
    #[error("argument `{0}` is renamed away and cannot have a default")]
    DefaultForRenamed(String),
    /// An argument was given a second default.
    #[error("argument `{0}` already has a default")]
    DefaultedTwice(String),
}

/// How a call in a tool's offered shape becomes a call in its own.
///
/// A mapping renames offered arguments to the tool's own names and fills the
/// tool's arguments the call left out. The default mapping changes nothing.
///
/// Applying a mapping twice gives what applying it once did: no name is both
/// offered and the tool's own, so a call already in the tool's shape is left as
/// it is. A call that spells one argument both ways is not rewritten, and
/// [`Self::validate`] refuses it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ArgumentMapping {
    renames: Vec<Rename>,
    defaults: Vec<(String, serde_json::Value)>,
    /// The name of the tool the offered one stands in for, which a refusal
    /// then speaks as the offered name.
    own_tool: Option<String>,
    /// The arguments the tool takes under its own names, when the mapping
    /// knows them, so a call naming anything else is refused.
    declared: Option<DeclaredArguments>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rename {
    offered: String,
    own: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DeclaredArguments {
    own: BTreeSet<String>,
    required: BTreeSet<String>,
}

impl ArgumentMapping {
    /// Adds a rename of the offered argument `offered` to the tool's own
    /// argument `own`.
    ///
    /// # Errors
    ///
    /// Returns [`ArgumentMappingError`] when the two names are the same or
    /// either is already part of another rename.
    pub fn renaming(
        mut self,
        offered: impl Into<String>,
        own: impl Into<String>,
    ) -> Result<Self, ArgumentMappingError> {
        let offered = offered.into();
        let own = own.into();
        if offered == own {
            return Err(ArgumentMappingError::RenamedToItself(offered));
        }
        for name in [&offered, &own] {
            if self.mentions(name) {
                return Err(ArgumentMappingError::RenamedTwice(name.clone()));
            }
        }
        if self.defaults.iter().any(|(defaulted, _)| *defaulted == offered) {
            return Err(ArgumentMappingError::DefaultForRenamed(offered));
        }
        self.renames.push(Rename { offered, own });
        Ok(self)
    }

    /// Adds `value` as the tool's own argument `own` when a call leaves it out.
    ///
    /// # Errors
    ///
    /// Returns [`ArgumentMappingError`] when `own` is an offered name this
    /// mapping renames away, or already has a default.
    pub fn defaulting(
        mut self,
        own: impl Into<String>,
        value: serde_json::Value,
    ) -> Result<Self, ArgumentMappingError> {
        let own = own.into();
        if self.renames.iter().any(|rename| rename.offered == own) {
            return Err(ArgumentMappingError::DefaultForRenamed(own));
        }
        if self.defaults.iter().any(|(defaulted, _)| *defaulted == own) {
            return Err(ArgumentMappingError::DefaultedTwice(own));
        }
        self.defaults.push((own, value));
        Ok(self)
    }

    /// Records that the offered tool stands in for the tool named `own`, so
    /// [`Self::offered_text`] writes that name as the offered one.
    ///
    /// The arguments are mapped the same either way.
    #[must_use]
    pub fn standing_in_for(mut self, own: impl Into<String>) -> Self {
        self.own_tool = Some(own.into());
        self
    }

    /// Tells the mapping which arguments the tool takes under its own names,
    /// and which of those it requires.
    ///
    /// A call may also use the offered names this mapping renames from, so a
    /// call in either shape is recognized. Anything else is refused by
    /// [`Self::validate`], and [`Self::canonical_arguments`] leaves such a call
    /// alone so the refusal is the one that is reported.
    #[must_use]
    pub fn declaring<I, R, N>(mut self, own: I, required: R) -> Self
    where
        I: IntoIterator<Item = N>,
        R: IntoIterator<Item = N>,
        N: Into<String>,
    {
        self.declared = Some(DeclaredArguments {
            own: own.into_iter().map(Into::into).collect(),
            required: required.into_iter().map(Into::into).collect(),
        });
        self
    }

    /// Whether the mapping leaves every call as it is.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.renames.is_empty() && self.defaults.is_empty()
    }

    /// Whether the mapping does anything at all, including checking the
    /// arguments against the ones the tool declared.
    #[must_use]
    pub fn is_active(&self) -> bool {
        !self.is_identity() || self.declared.is_some()
    }

    /// The call's arguments in the tool's own shape, or `None` when they
    /// already are, are not an object, spell an argument both ways, or name
    /// an argument the tool does not take.
    #[must_use]
    pub fn canonical_arguments(&self, arguments: &serde_json::Value) -> Option<serde_json::Value> {
        let object = arguments.as_object()?;
        if self.both_spellings(object).is_some() {
            return None;
        }
        if let Some(declared) = &self.declared
            && object.keys().any(|name| !self.is_declared(declared, name))
        {
            return None;
        }
        let mut canonical = object.clone();
        let mut changed = false;
        for rename in &self.renames {
            if let Some(value) = canonical.remove(&rename.offered) {
                canonical.insert(rename.own.clone(), value);
                changed = true;
            }
        }
        for (own, value) in &self.defaults {
            if !canonical.contains_key(own) {
                canonical.insert(own.clone(), value.clone());
                changed = true;
            }
        }
        changed.then_some(serde_json::Value::Object(canonical))
    }

    /// Refuses a call that gives one argument under both its offered name and
    /// the tool's own, since neither can be told to win.
    ///
    /// # Errors
    ///
    /// Returns the refusal the model reads.
    pub fn validate(&self, arguments: &serde_json::Value) -> Result<(), String> {
        let Some(object) = arguments.as_object() else {
            return Ok(());
        };
        if let Some(rename) = self.both_spellings(object) {
            return Err(format!(
                "argument `{}` was also given as `{}`; give it once",
                rename.offered, rename.own
            ));
        }
        let Some(declared) = &self.declared else {
            return Ok(());
        };
        if let Some(unknown) = object.keys().find(|name| !self.is_declared(declared, name)) {
            return Err(format!("unknown argument `{unknown}`"));
        }
        let canonical = self.canonical_arguments(arguments);
        let canonical = canonical.as_ref().and_then(serde_json::Value::as_object);
        let present = canonical.unwrap_or(object);
        match declared.required.iter().find(|name| !present.contains_key(*name)) {
            Some(missing) => Err(format!("missing required argument `{missing}`")),
            None => Ok(()),
        }
    }

    /// `text` with the tool's own name written as `offered_tool`, and each of
    /// its own argument names as the offered one, so a refusal speaks the
    /// names the model was given.
    ///
    /// Only whole names are rewritten: `old_string` inside `old_strings` stays.
    /// The tool's name is rewritten only once [`Self::standing_in_for`] named
    /// it.
    #[must_use]
    pub fn offered_text(&self, text: &str, offered_tool: &str) -> String {
        let text = match &self.own_tool {
            Some(own) => rename_word(text, own, offered_tool),
            None => text.to_owned(),
        };
        self.renames
            .iter()
            .fold(text, |text, rename| rename_word(&text, &rename.own, &rename.offered))
    }

    /// `error` in the names the model was offered, as [`Self::offered_text`]
    /// writes them.
    ///
    /// A denial keeps its words: the permission gate writes it, and some
    /// denials carry a structured body that rewriting could break.
    #[must_use]
    pub fn offered_error(&self, error: ToolError, offered_tool: &str) -> ToolError {
        let offered = |text: String| self.offered_text(&text, offered_tool);
        match error {
            ToolError::InvalidArguments(text) => ToolError::InvalidArguments(offered(text)),
            ToolError::Unsupported(text) => ToolError::Unsupported(offered(text)),
            ToolError::Failed(text) => ToolError::Failed(offered(text)),
            ToolError::Reported { message, observations } => ToolError::Reported {
                message: offered(message),
                observations,
            },
            error @ (ToolError::Denied(_) | ToolError::Cancelled) => error,
        }
    }

    fn mentions(&self, name: &str) -> bool {
        self.renames
            .iter()
            .any(|rename| rename.offered == name || rename.own == name)
    }

    fn both_spellings(&self, object: &serde_json::Map<String, serde_json::Value>) -> Option<&Rename> {
        self.renames
            .iter()
            .find(|rename| object.contains_key(&rename.offered) && object.contains_key(&rename.own))
    }

    fn is_declared(&self, declared: &DeclaredArguments, name: &str) -> bool {
        declared.own.contains(name) || self.renames.iter().any(|rename| rename.offered == name)
    }
}

/// `text` with every whole-word `from` written as `to`.
///
/// A word is a run of ASCII letters, digits, and underscores, the characters a
/// tool or argument name is made of, so `edit_file` inside `edit_file_v2` is
/// left alone.
fn rename_word(text: &str, from: &str, to: &str) -> String {
    if from.is_empty() {
        return text.to_owned();
    }
    let mut renamed = String::with_capacity(text.len());
    let mut rest = text;
    let mut previous: Option<char> = None;
    while let Some(index) = rest.find(from) {
        let before = rest[..index].chars().next_back().or(previous);
        let after = rest[index + from.len()..].chars().next();
        renamed.push_str(&rest[..index]);
        if before.is_some_and(word_character) || after.is_some_and(word_character) {
            renamed.push_str(from);
        } else {
            renamed.push_str(to);
        }
        previous = from.chars().next_back();
        rest = &rest[index + from.len()..];
    }
    renamed.push_str(rest);
    renamed
}

const fn word_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || character == '_'
}

#[cfg(test)]
mod tests;
