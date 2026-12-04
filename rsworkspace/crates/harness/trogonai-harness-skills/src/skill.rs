//! A skill the workspace offers, and how one is picked out of the catalog.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::contract::{InvalidSkillNameError, SkillSource, invalid_skill_name_cause};

/// A name that can only ever name a directory directly inside its root.
///
/// Held once here, a name that exists is a name that already passed.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SkillName(String);

impl SkillName {
    /// The name, or a refusal.
    ///
    /// This is the same rule frontmatter is held to, so a name that survived
    /// discovery survives this. [`invalid_skill_name_cause`] answers with the
    /// cause for callers that have to report which rule was broken.
    pub fn new(name: impl Into<String>) -> Result<Self, InvalidSkillNameError> {
        let name = name.into();
        if invalid_skill_name_cause(name.as_bytes()).is_some() {
            return Err(InvalidSkillNameError);
        }
        Ok(Self(name))
    }

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SkillName {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl AsRef<str> for SkillName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// One skill in the catalog: what it is called, what it says it does, and where
/// it was found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    name: SkillName,
    description: String,
    path: PathBuf,
    source: SkillSource,
    read_authority: Option<PathBuf>,
}

impl Skill {
    /// A skill with no read authority beyond its own directory.
    #[must_use]
    pub fn new(name: SkillName, description: String, path: PathBuf, source: SkillSource) -> Self {
        Self {
            name,
            description,
            path,
            source,
            read_authority: None,
        }
    }

    /// The same skill, allowed to be read through `authority`.
    ///
    /// A skill reached through a symlinked root is read under the directory the
    /// link resolved to, not the one it was listed in. Managed installs have no
    /// authority at all, which is what keeps them strict.
    #[must_use]
    pub fn with_read_authority(mut self, authority: PathBuf) -> Self {
        self.read_authority = Some(authority);
        self
    }

    /// What the skill is called.
    #[must_use]
    pub fn name(&self) -> &SkillName {
        &self.name
    }

    /// What the skill says it does.
    #[must_use]
    pub fn description(&self) -> &str {
        &self.description
    }

    /// The directory the skill was found in.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The root the skill came from.
    #[must_use]
    pub fn source(&self) -> SkillSource {
        self.source
    }

    /// The directory the skill's files may be read under, when that is not its
    /// own path.
    #[must_use]
    pub fn read_authority(&self) -> Option<&Path> {
        self.read_authority.as_deref()
    }

    /// Whether the runtime installed this skill itself.
    #[must_use]
    pub fn is_managed_install(&self) -> bool {
        self.source == SkillSource::GlobalTrogonai
    }
}

/// The three kinds of root a skill can come from, in the order a menu shows
/// them.
///
/// The order is the order of [`SkillGroup::ALL`], so there is one place to read it and no rank
/// to keep in step with the labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkillGroup {
    /// Skills the runtime installed.
    ManagedInstalls,
    /// Skills the workspace ships under `skills/`.
    WorkspaceSkills,
    /// Skills found in another tool's directory layout.
    CompatibilityRoots,
}

impl SkillGroup {
    /// Every group, in display order.
    pub const ALL: [Self; 3] = [Self::ManagedInstalls, Self::WorkspaceSkills, Self::CompatibilityRoots];

    /// The heading a menu puts above the group.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ManagedInstalls => "Managed installs",
            Self::WorkspaceSkills => "Workspace skills",
            Self::CompatibilityRoots => "Compatibility roots",
        }
    }
}

impl SkillSource {
    /// Which group a menu files this root under.
    #[must_use]
    pub const fn group(self) -> SkillGroup {
        match self {
            Self::GlobalTrogonai => SkillGroup::ManagedInstalls,
            Self::WorkspaceTrogonai | Self::WorkspaceShared => SkillGroup::WorkspaceSkills,
            Self::WorkspaceOpencode
            | Self::WorkspaceCodex
            | Self::WorkspaceClaude
            | Self::WorkspaceAgents
            | Self::WorkspaceClaw
            | Self::GlobalOpencode
            | Self::GlobalCodex
            | Self::GlobalClaude
            | Self::GlobalAgents
            | Self::GlobalClaw => SkillGroup::CompatibilityRoots,
        }
    }

    /// The root spelled out, for a listing that has room for it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::WorkspaceTrogonai => "workspace .trogonai-agent/skills",
            Self::WorkspaceShared => "workspace skills/",
            Self::WorkspaceOpencode => "workspace .opencode/skills",
            Self::WorkspaceCodex => "workspace .codex/skills",
            Self::WorkspaceClaude => "workspace .claude/skills",
            Self::WorkspaceAgents => "workspace .agents/skills",
            Self::WorkspaceClaw => "workspace .claw/skills",
            Self::GlobalTrogonai => "global ~/.trogonai-agent/skills",
            Self::GlobalOpencode => "global ~/.config/opencode/skills",
            Self::GlobalCodex => "global ~/.codex/skills",
            Self::GlobalClaude => "global ~/.claude/skills",
            Self::GlobalAgents => "global ~/.agents/skills",
            Self::GlobalClaw => "global ~/.claw/skills",
        }
    }

    /// The root abbreviated, for a row that has to fit beside a name.
    #[must_use]
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::WorkspaceTrogonai => "workspace .trogonai-agent",
            Self::WorkspaceShared => "workspace skills/",
            Self::WorkspaceOpencode => "workspace .opencode",
            Self::WorkspaceCodex => "workspace .codex",
            Self::WorkspaceClaude => "workspace .claude",
            Self::WorkspaceAgents => "workspace .agents",
            Self::WorkspaceClaw => "workspace .claw",
            Self::GlobalTrogonai => "global .trogonai-agent",
            Self::GlobalOpencode => "global opencode",
            Self::GlobalCodex => "global .codex",
            Self::GlobalClaude => "global .claude",
            Self::GlobalAgents => "global .agents",
            Self::GlobalClaw => "global .claw",
        }
    }
}

/// What a name, and possibly a location, resolved to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillResolution<'a> {
    /// Exactly one skill answers.
    Found(&'a Skill),
    /// Nothing in the catalog answers.
    NotFound,
    /// Two roots define the name, so the caller has to say which it meant.
    AmbiguousName,
    /// A skill sits at that location under a different name, which means the
    /// catalog moved since the caller last read it.
    NameLocationMismatch,
}

/// The skill a name means, with a location to break a tie.
///
/// A location names a directory, so it identifies a skill outright: the name is
/// then only checked to be the one the caller expected.
#[must_use]
pub fn resolve_skill<'a>(skills: &'a [Skill], name: &str, location: Option<&Path>) -> SkillResolution<'a> {
    if let Some(exact_location) = location {
        for skill in skills {
            if skill.path != exact_location {
                continue;
            }
            if skill.name.as_str() != name {
                return SkillResolution::NameLocationMismatch;
            }
            return SkillResolution::Found(skill);
        }
        return SkillResolution::NotFound;
    }

    let mut found: Option<&Skill> = None;
    for skill in skills {
        if skill.name.as_str() != name {
            continue;
        }
        if found.is_some() {
            return SkillResolution::AmbiguousName;
        }
        found = Some(skill);
    }
    match found {
        Some(skill) => SkillResolution::Found(skill),
        None => SkillResolution::NotFound,
    }
}

/// The root to show beside a skill, and nothing when the name is enough.
///
/// Printing the root next to every skill is noise; printing it next to none of
/// them makes two skills with one name indistinguishable.
#[must_use]
pub fn display_source(skills: &[Skill], selected: &Skill) -> Option<SkillSource> {
    let mut matching_names = 0usize;
    for skill in skills {
        if skill.name != selected.name {
            continue;
        }
        matching_names += 1;
        if matching_names > 1 {
            return Some(selected.source);
        }
    }
    None
}
