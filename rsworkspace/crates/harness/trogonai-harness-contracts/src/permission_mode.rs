//! How much the runtime asks before acting.

use serde::{Deserialize, Serialize};

/// How much the runtime asks before acting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// Confirm every action that is not read-only.
    Ask,
    /// Confirm only unresolved sensitive actions. The shipped default.
    #[default]
    Auto,
    /// Confirm nothing.
    Yolo,
}

impl PermissionMode {
    /// The name this mode is written as, in settings and in status output.
    ///
    /// Deliberately the same three strings the serde representation uses: a mode a person reads
    /// in a status line and then types into a config file has to round-trip, and two
    /// independent spellings of the same three variants is how that stops being true.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Auto => "auto",
            Self::Yolo => "yolo",
        }
    }

    /// The human-readable name shown in status and permission surfaces.
    ///
    /// This differs from [`Self::label`] only for unrestricted mode: persisted
    /// configuration retains `yolo`, while user-facing output says
    /// `full access`.
    #[must_use]
    pub const fn display_label(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Auto => "auto",
            Self::Yolo => "full access",
        }
    }

    /// Every mode, in the order a person is offered them.
    pub const ALL: [Self; 3] = [Self::Ask, Self::Auto, Self::Yolo];

    /// The mode this word names, if it names one.
    ///
    /// Read leniently about case because this reads what a person typed into a
    /// settings file, where `Auto` and `auto` are plainly the same intent, and
    /// refusing one of them teaches nothing. For the same reason unrestricted
    /// mode also answers to what status output calls it: a person who read
    /// `full access` on screen and wrote it down has named the mode, whether or
    /// not they knew the persisted spelling.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.eq_ignore_ascii_case("full-access") || raw.eq_ignore_ascii_case("full access") {
            return Some(Self::Yolo);
        }
        Self::ALL
            .into_iter()
            .find(|mode| raw.eq_ignore_ascii_case(mode.label()))
    }
}

impl std::fmt::Display for PermissionMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.label())
    }
}
