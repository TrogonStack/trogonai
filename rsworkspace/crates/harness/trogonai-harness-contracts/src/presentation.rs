//! What a tool call is called while it runs.
//!
//! `tool_dispatch.Tool` carries five presentation fields plus an optional
//! `presentation_fn` that may replace all five once the arguments are parsed.
//! Five fields and an override that shadows them is one value and a way to
//! compute it, so [`CallPresentation`] is the value and
//! [`Tool::presentation_for`](crate::Tool::presentation_for) is the way.
//!
//! None of this reaches the model. It is what a surface shows a person while
//! the call runs, which is why it is not part of
//! [`ToolSpec`](crate::ToolSpec): a field on the spec would be serialized and
//! sent to the provider.

use std::borrow::Cow;

use trogonai_harness_types::ToolActivityKind;

/// Which argument names the call in the line a person reads.
///
/// The mapping is the whole meaning of the enum, so it lives on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LabelArgKind {
    /// Nothing in the arguments names this call.
    #[default]
    None,
    /// The `name` argument.
    Name,
    /// The `path` argument.
    Path,
    /// The `pattern` argument.
    Pattern,
    /// The `url` argument.
    Url,
    /// The `command` argument.
    Command,
    /// The `description` argument.
    Description,
    /// The `source` argument.
    Source,
    /// The `resource` argument.
    Resource,
    /// The `old_path` argument.
    OldPath,
    /// The `action` argument.
    Action,
    /// The `query` argument.
    Query,
    /// The `server` argument.
    Server,
    /// The `selector` argument.
    Selector,
    /// The `session_id` argument.
    SessionId,
}

impl LabelArgKind {
    /// The argument this kind reads, if it reads one.
    #[must_use]
    pub const fn argument_name(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Name => Some("name"),
            Self::Path => Some("path"),
            Self::Pattern => Some("pattern"),
            Self::Url => Some("url"),
            Self::Command => Some("command"),
            Self::Description => Some("description"),
            Self::Source => Some("source"),
            Self::Resource => Some("resource"),
            Self::OldPath => Some("old_path"),
            Self::Action => Some("action"),
            Self::Query => Some("query"),
            Self::Server => Some("server"),
            Self::Selector => Some("selector"),
            Self::SessionId => Some("session_id"),
        }
    }
}

/// How one call is described while it runs and once it has.
///
/// The labels are [`Cow`] so a tool whose presentation never changes costs no
/// allocation to describe, while one that computes a label from the arguments
/// can still own it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallPresentation {
    /// What kind of work this is, for a surface that has an icon per kind.
    pub activity_kind: ToolActivityKind,
    /// Shown while the call runs.
    pub action_label: Cow<'static, str>,
    /// Shown once it has finished.
    pub completed_action_label: Cow<'static, str>,
    /// Which argument names the call.
    pub label_arg_kind: LabelArgKind,
    /// Shown in place of that argument when the call did not supply it.
    pub label_arg_default: Cow<'static, str>,
}

impl CallPresentation {
    /// Default action label shown while a tool is working.
    pub const DEFAULT_ACTION_LABEL: &'static str = "Working";
    /// Default label shown when a tool completes.
    pub const DEFAULT_COMPLETED_ACTION_LABEL: &'static str = "Completed";

    /// A presentation with default activity labels and no tool-specific name.
    #[must_use]
    pub const fn new(activity_kind: ToolActivityKind) -> Self {
        Self {
            activity_kind,
            action_label: Cow::Borrowed(Self::DEFAULT_ACTION_LABEL),
            completed_action_label: Cow::Borrowed(Self::DEFAULT_COMPLETED_ACTION_LABEL),
            label_arg_kind: LabelArgKind::None,
            label_arg_default: Cow::Borrowed(""),
        }
    }

    /// Replaces both labels.
    #[must_use]
    pub fn labelled(mut self, running: impl Into<Cow<'static, str>>, completed: impl Into<Cow<'static, str>>) -> Self {
        self.action_label = running.into();
        self.completed_action_label = completed.into();
        self
    }

    /// Names the call after one of its arguments, showing `default` when the
    /// call did not supply it.
    #[must_use]
    pub fn naming(mut self, kind: LabelArgKind, default: impl Into<Cow<'static, str>>) -> Self {
        self.label_arg_kind = kind;
        self.label_arg_default = default.into();
        self
    }

    /// What the arguments call this specific call, if they call it anything.
    ///
    /// An argument that is present but not a string reads as absent, because a
    /// label is text and a number rendered into the running line would be a
    /// number nobody asked to see.
    #[must_use]
    pub fn label_value<'a>(&self, arguments: &'a serde_json::Value) -> Option<&'a str> {
        arguments.get(self.label_arg_kind.argument_name()?)?.as_str()
    }

    /// [`CallPresentation::label_value`], falling back to the default the tool
    /// declared for exactly this case.
    #[must_use]
    pub fn label<'a>(&'a self, arguments: &'a serde_json::Value) -> &'a str {
        self.label_value(arguments).unwrap_or(&self.label_arg_default)
    }
}

#[cfg(test)]
mod tests;
