use super::StatuslineChoice;
use crate::catalog::SettingId;

/// Every status-line part a person can show or hide.
pub const STATUSLINE_CHOICES: [StatuslineChoice; 4] = [
    StatuslineChoice {
        label: "Context",
        description: "Show context-window usage",
        setting: SettingId::StatuslineContext,
    },
    StatuslineChoice {
        label: "Session",
        description: "Show the current session title",
        setting: SettingId::StatuslineSession,
    },
    StatuslineChoice {
        label: "Workspace",
        description: "Show the workspace path and Git branch",
        setting: SettingId::StatuslineWorkspace,
    },
    StatuslineChoice {
        label: "Plan limits",
        description: "Show the provider plan's fullest limit window",
        setting: SettingId::StatuslinePlan,
    },
];
