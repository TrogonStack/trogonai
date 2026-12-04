use super::{Category, SettingId, Spec};

pub(crate) const SPECS: [Spec; SettingId::ALL.len()] = [
    Spec {
        id: SettingId::StatuslineContext,
        category: Category::Interface,
        label: "Status line context",
        description: "Show context usage in the status line",
    },
    Spec {
        id: SettingId::StatuslineSession,
        category: Category::Interface,
        label: "Status line session",
        description: "Show the session title in the status line",
    },
    Spec {
        id: SettingId::StatuslineWorkspace,
        category: Category::Interface,
        label: "Status line workspace",
        description: "Show the workspace path and Git branch in the status line",
    },
    Spec {
        id: SettingId::StatuslinePlan,
        category: Category::Interface,
        label: "Status line plan limits",
        description: "Show the provider plan's fullest limit window in the status line",
    },
    Spec {
        id: SettingId::SlashMenuCategories,
        category: Category::Interface,
        label: "Slash menu categories",
        description: "Show categories and skill sources in slash-command results",
    },
    Spec {
        id: SettingId::CollapseToolCalls,
        category: Category::Interface,
        label: "Collapse tool calls",
        description: "Show only a summary for each group of tool calls",
    },
    Spec {
        id: SettingId::SessionTitles,
        category: Category::Agent,
        label: "Session titles",
        description: "Generate a short session title from the first prompt",
    },
    Spec {
        id: SettingId::Model,
        category: Category::Agent,
        label: "Model",
        description: "Choose the model used for new turns",
    },
    Spec {
        id: SettingId::Effort,
        category: Category::Agent,
        label: "Reasoning effort",
        description: "Control how much reasoning the model applies",
    },
    Spec {
        id: SettingId::FastMode,
        category: Category::Agent,
        label: "Fast mode",
        description: "Use faster inference when the model supports it",
    },
    Spec {
        id: SettingId::PermissionMode,
        category: Category::Agent,
        label: "Permission mode",
        description: "Choose when Trogonai asks before taking actions",
    },
    Spec {
        id: SettingId::SoundLevel,
        category: Category::Notifications,
        label: "Sound level",
        description: "Choose off, on, or max interface sounds",
    },
    Spec {
        id: SettingId::StartupScrollback,
        category: Category::Advanced,
        label: "Startup scrollback",
        description: "Restore terminal output when Trogonai starts",
    },
    Spec {
        id: SettingId::PromptHistory,
        category: Category::Advanced,
        label: "Prompt history",
        description: "Save accepted prompts and slash commands for composer history",
    },
];
