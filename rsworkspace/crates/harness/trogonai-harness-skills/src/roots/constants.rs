use crate::contract::{RootPolicy, RootSpec, SkillSource};

/// Roots looked for at the workspace root and each ancestor below home.
///
/// `.trogonai-agent/skills` and `skills/` are this product's own; the rest are the conventions other agent
/// installs already put on disk, read so a workspace that set them up once does
/// not have to set them up again.
pub const WORKSPACE_ROOTS: [RootSpec<'static>; 7] = [
    RootSpec::new(SkillSource::WorkspaceTrogonai, ".trogonai-agent/skills"),
    RootSpec::new(SkillSource::WorkspaceShared, "skills"),
    RootSpec::new(SkillSource::WorkspaceOpencode, ".opencode/skills"),
    RootSpec::new(SkillSource::WorkspaceCodex, ".codex/skills"),
    RootSpec::new(SkillSource::WorkspaceClaude, ".claude/skills"),
    RootSpec::new(SkillSource::WorkspaceAgents, ".agents/skills"),
    RootSpec::new(SkillSource::WorkspaceClaw, ".claw/skills"),
];

/// Home-relative roots looked for after the managed install root.
pub const GLOBAL_ROOTS: [RootSpec<'static>; 5] = [
    RootSpec::new(SkillSource::GlobalOpencode, ".config/opencode/skills"),
    RootSpec::new(SkillSource::GlobalCodex, ".codex/skills"),
    RootSpec::new(SkillSource::GlobalClaude, ".claude/skills"),
    RootSpec::new(SkillSource::GlobalAgents, ".agents/skills"),
    RootSpec::new(SkillSource::GlobalClaw, ".claw/skills"),
];

/// Where this product looks for skills.
///
/// Discovery takes a policy rather than reading this directly, so an embedder that ships a
/// different set of roots says so by passing its own.
pub const ROOT_POLICY: RootPolicy<'static> = RootPolicy {
    workspace_roots: &WORKSPACE_ROOTS,
    managed_root_source: Some(SkillSource::GlobalTrogonai),
    global_roots: &GLOBAL_ROOTS,
};
