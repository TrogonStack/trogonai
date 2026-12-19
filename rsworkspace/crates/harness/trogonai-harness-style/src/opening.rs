//! Opening context a style puts in front of the model when a session starts.

mod constants;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use trogonai_harness_host::{FileSystem, FsError};

use crate::instructions::{
    DiscoveredInstruction, InstructionDiscovery, InstructionGrant, InstructionOrigin, InstructionTrust,
    InstructionsError, discover_instructions,
};

use constants::TRUNCATION_MARK;

/// Render a prefix from the host facts, granted guidance and visible skills.
pub type FirstUserRenderer = fn(&Opening<'_>, &[DiscoveredInstruction], &[ListedSkill]) -> String;

/// Render a system message. The final arguments are the selected replacement
/// and addendum, each subject to the same trust checks as project guidance.
pub type SystemRenderer =
    fn(&Opening<'_>, &[DiscoveredInstruction], &[ListedSkill], Option<&str>, Option<&str>) -> String;

/// Which message the composed opening belongs to.
#[derive(Debug, Clone, Copy)]
pub enum OpeningKind {
    /// A context block in front of the first user message.
    FirstUser,
    /// Independently named sections of the system prompt.
    SystemSections,
    /// Use a supplied prefix renderer, retaining first-prompt placement.
    RenderedFirstUser(FirstUserRenderer),
    /// Write the first task as a trimmed, newline-terminated file after a rendered prefix.
    TaskFile(FirstUserRenderer),
    /// Use a supplied system renderer, retaining granted file selection.
    RenderedSystem(SystemRenderer),
}

/// Which skill keeps a colliding name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SkillCollision {
    /// A later directory replaces an earlier one of the same name.
    LaterWins,
    /// The first directory that named a skill keeps it.
    FirstWins,
}

/// One directory a style lists skills from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillRoot {
    /// Directory that holds one folder per skill.
    pub directory: PathBuf,
    /// Whether this directory is user, agent or project material.
    pub origin: InstructionOrigin,
}

/// Explicit host inputs for a launch. A path identifies a source but grants
/// no access to it. File discovery still checks the grant and project trust.
#[derive(Debug, Clone)]
pub struct OpeningHost {
    /// The only paths available to guidance and skill discovery.
    pub grant: InstructionGrant,
    /// Whether the project may contribute instructions and skills.
    pub trust: InstructionTrust,
    /// Repository containing the working directory.
    pub project_root: Option<PathBuf>,
    /// The style's user configuration directory, if provided.
    pub agent_dir: Option<PathBuf>,
    /// Installation root used for documentation references only.
    pub package_root: Option<PathBuf>,
    /// Operating system including its release, when supplied.
    pub os: Option<String>,
    /// Machine architecture, when supplied.
    pub arch: Option<String>,
    /// Local calendar date, when supplied.
    pub date: Option<String>,
}

impl OpeningHost {
    /// The stock launch grants only the workspace, with no additional paths.
    #[must_use]
    pub fn workspace_only(workspace: &Path) -> Self {
        Self {
            grant: InstructionGrant::only(workspace),
            trust: InstructionTrust::Unavailable,
            project_root: None,
            agent_dir: None,
            package_root: None,
            os: None,
            arch: None,
            date: None,
        }
    }

    /// Use only a granted root containing the working directory.
    #[must_use]
    pub fn repository(&self, cwd: &Path) -> Option<&Path> {
        self.project_root
            .as_deref()
            .filter(|root| cwd.starts_with(root) && self.grant.covers(root))
    }
}

/// Host-supplied documentation locations, when the host granted them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpeningDocs<'a> {
    /// Main documentation file.
    pub readme: &'a Path,
    /// Directory of further documents.
    pub docs: &'a Path,
    /// Directory of examples.
    pub examples: &'a Path,
}

/// Model identity a system-prompt style may name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpeningModel<'a> {
    /// Catalog identifier.
    pub id: &'a str,
    /// Display name, when the host has one.
    pub name: &'a str,
    /// Provider the request is sent to.
    pub provider: &'a str,
}

/// Facts the host supplied for this opening. None of them is read from
/// process environment variables.
#[derive(Debug, Clone, Copy)]
pub struct OpeningFacts<'a> {
    /// Working directory the session is running in.
    pub cwd: &'a Path,
    /// Calendar date, when the host named one.
    pub date: Option<&'a str>,
    /// Operating system name, when the host named one.
    pub os: Option<&'a str>,
    /// Machine architecture, when the host named one.
    pub arch: Option<&'a str>,
    /// Shell name, when the host named one.
    pub shell: Option<&'a str>,
    /// Repository root, when the host or a granted walk found one.
    pub git_root: Option<&'a Path>,
    /// Model the prompt is for, when the host knows it at session start.
    pub model: Option<OpeningModel<'a>>,
    /// Tools the style offers, in the order it offers them.
    pub tools: &'a [&'a str],
    /// Documentation locations, when the host granted them.
    pub docs: Option<OpeningDocs<'a>>,
    /// Integration names the host listed. Empty means none were supplied.
    pub integrations: &'a [&'a str],
    /// Whether this opening includes an environment section.
    pub include_environment: bool,
}

/// Inputs that compose one style's opening context.
#[derive(Debug, Clone)]
pub struct Opening<'a> {
    /// Where the composed context is placed.
    pub kind: OpeningKind,
    /// How colliding skill names are resolved.
    pub collision: SkillCollision,
    /// Character cap for one guidance file, when the style truncates.
    pub max_instruction_chars: Option<usize>,
    /// Host-supplied facts.
    pub facts: OpeningFacts<'a>,
    /// Skill directories, in the order they are scanned.
    pub skill_roots: &'a [SkillRoot],
    /// Replacement prompt files, first granted readable file wins.
    pub replace_candidates: &'a [PathBuf],
    /// Appended prompt files, first granted readable file wins.
    pub append_candidates: &'a [PathBuf],
}

/// The opening a session applies once its files have been read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OpeningContext {
    first_user: String,
    task_file: bool,
    system_prompt: Option<String>,
}

impl OpeningContext {
    /// Text placed in front of the first user message, empty when none.
    #[must_use]
    pub fn first_user_prefix(&self) -> &str {
        &self.first_user
    }

    /// System prompt this opening built, when it owns that prompt.
    #[must_use]
    pub fn system_prompt(&self) -> Option<&str> {
        self.system_prompt.as_deref()
    }

    /// `prompt` with this opening in front of it.
    #[must_use]
    pub fn apply_first_prompt(&self, prompt: &str) -> String {
        if self.task_file {
            format!("{}{}\n", self.first_user, prompt.trim())
        } else if self.first_user.is_empty() {
            prompt.to_owned()
        } else {
            format!("{}{prompt}", self.first_user)
        }
    }
}

/// Why opening context could not be composed.
#[derive(Debug, thiserror::Error)]
pub enum OpeningError {
    /// A granted guidance or skill file exists and could not be read.
    #[error(transparent)]
    Instructions(#[from] InstructionsError),
}

/// Builds the opening context a style session starts with.
///
/// Discovery uses the same grant and trust as [`crate::discover_instructions`].
/// Paths outside the grant are not read. User skill roots still apply when
/// the project is untrusted. Project files and project skills do not.
///
/// # Errors
///
/// Returns [`OpeningError`] when a granted candidate exists but cannot be
/// read or is not UTF-8.
pub async fn compose_opening(
    files: &dyn FileSystem,
    discovery: &InstructionDiscovery<'_>,
    opening: &Opening<'_>,
) -> Result<OpeningContext, OpeningError> {
    let discovered = discover_instructions(files, discovery).await?;
    let skills = collect_skills(files, discovery, opening).await?;
    match opening.kind {
        OpeningKind::FirstUser | OpeningKind::RenderedFirstUser(_) | OpeningKind::TaskFile(_) => {
            let render = match opening.kind {
                OpeningKind::RenderedFirstUser(render) | OpeningKind::TaskFile(render) => render,
                _ => first_user_opening,
            };
            Ok(OpeningContext {
                first_user: render(opening, &discovered, &skills),
                task_file: matches!(opening.kind, OpeningKind::TaskFile(_)),
                system_prompt: None,
            })
        }
        OpeningKind::SystemSections | OpeningKind::RenderedSystem(_) => {
            let replacement = first_granted_text(files, discovery, opening.replace_candidates).await?;
            let append = first_granted_text(files, discovery, opening.append_candidates).await?;
            let render = match opening.kind {
                OpeningKind::RenderedSystem(render) => render,
                _ => system_opening,
            };
            Ok(OpeningContext {
                first_user: String::new(),
                task_file: false,
                system_prompt: Some(render(
                    opening,
                    &discovered,
                    &skills,
                    replacement.as_deref(),
                    append.as_deref(),
                )),
            })
        }
    }
}

/// One enabled skill selected by discovery after grant and collision checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedSkill {
    /// Name from the skill metadata or its directory.
    pub name: String,
    /// Text describing when to use the skill.
    pub description: String,
    /// Granted path to the skill instructions.
    pub path: PathBuf,
}

fn first_user_opening(opening: &Opening<'_>, discovered: &[DiscoveredInstruction], skills: &[ListedSkill]) -> String {
    let mut body = String::from("<context>\n");
    if opening.facts.include_environment {
        body.push_str(&environment_section(&opening.facts));
    }
    for file in discovered
        .iter()
        .filter(|file| file.origin() == InstructionOrigin::User)
    {
        body.push_str(&guidance_block(
            "user_instructions",
            file,
            opening.max_instruction_chars,
        ));
    }
    for file in discovered
        .iter()
        .filter(|file| file.origin() != InstructionOrigin::User)
    {
        body.push_str(&guidance_block(
            "project_instructions",
            file,
            opening.max_instruction_chars,
        ));
    }
    if !skills.is_empty() {
        body.push_str("<skills>\n");
        for skill in skills {
            body.push_str(&skill_lines(skill, "path"));
        }
        body.push_str("</skills>\n");
    }
    if !opening.facts.integrations.is_empty() {
        body.push_str("<integrations>\n");
        for name in opening.facts.integrations {
            body.push_str(name);
            body.push('\n');
        }
        body.push_str("</integrations>\n");
    }
    body.push_str("</context>\n\n");
    body
}

fn environment_section(facts: &OpeningFacts<'_>) -> String {
    let mut section = String::from("<environment>\n");
    section.push_str("cwd: ");
    section.push_str(&forward_slashes(facts.cwd));
    section.push('\n');
    if let Some(os) = facts.os {
        section.push_str("os: ");
        section.push_str(os);
        section.push('\n');
    }
    if let Some(arch) = facts.arch {
        section.push_str("arch: ");
        section.push_str(arch);
        section.push('\n');
    }
    if let Some(shell) = facts.shell {
        section.push_str("shell: ");
        section.push_str(shell);
        section.push('\n');
    }
    if let Some(date) = facts.date {
        section.push_str("date: ");
        section.push_str(date);
        section.push('\n');
    }
    if let Some(git_root) = facts.git_root {
        section.push_str("git_root: ");
        section.push_str(&forward_slashes(git_root));
        section.push('\n');
    }
    section.push_str("</environment>\n");
    section
}

fn guidance_block(tag: &str, file: &DiscoveredInstruction, max_chars: Option<usize>) -> String {
    let path = forward_slashes(file.path());
    let content = cut_guidance(file.content(), max_chars, file.path());
    format!("<{tag} path=\"{path}\">\n{content}</{tag}>\n")
}

fn cut_guidance(content: &str, max_chars: Option<usize>, path: &Path) -> String {
    let Some(max) = max_chars else {
        return ensure_trailing_newline(content);
    };
    if content.chars().count() <= max {
        return ensure_trailing_newline(content);
    }
    let cut: String = content.chars().take(max).collect();
    let mark = if max == constants::FREEHAND_INSTRUCTION_CHARS {
        TRUNCATION_MARK.to_owned()
    } else {
        format!("[cut at {max} characters; complete file:")
    };
    format!("{cut}\n{mark} {}]\n", path.display())
}

fn ensure_trailing_newline(content: &str) -> String {
    if content.ends_with('\n') {
        content.to_owned()
    } else {
        format!("{content}\n")
    }
}

fn skill_lines(skill: &ListedSkill, location_label: &str) -> String {
    format!(
        "name: {}\ndescription: {}\n{location_label}: {}\n",
        skill.name,
        skill.description,
        forward_slashes(&skill.path)
    )
}

fn system_opening(
    opening: &Opening<'_>,
    discovered: &[DiscoveredInstruction],
    skills: &[ListedSkill],
    replacement: Option<&str>,
    append: Option<&str>,
) -> String {
    let mut prompt = String::new();
    prompt.push_str("<preamble>\n");
    if let Some(text) = replacement {
        prompt.push_str(&ensure_trailing_newline(text));
    } else {
        prompt.push_str("Work in the current directory with the tools listed below.\n");
    }
    prompt.push_str("</preamble>\n");
    if replacement.is_none() {
        prompt.push_str("<tools>\n");
        for tool in opening.facts.tools {
            prompt.push_str(tool);
            prompt.push('\n');
        }
        prompt.push_str("</tools>\n");
        prompt.push_str("<rules>\n");
        prompt.push_str("Read a path before you change it, keep each edit small, and run the project's checks.\n");
        prompt.push_str("</rules>\n");
    }
    if let Some(docs) = opening.facts.docs {
        prompt.push_str("<docs>\n");
        prompt.push_str(&forward_slashes(docs.readme));
        prompt.push('\n');
        prompt.push_str(&forward_slashes(docs.docs));
        prompt.push('\n');
        prompt.push_str(&forward_slashes(docs.examples));
        prompt.push('\n');
        prompt.push_str("</docs>\n");
    }
    if !discovered.is_empty() {
        prompt.push_str("<project_context>\n");
        for file in discovered {
            prompt.push_str(&guidance_block(
                "project_instructions",
                file,
                opening.max_instruction_chars,
            ));
        }
        prompt.push_str("</project_context>\n");
    }
    if !skills.is_empty() && lists_skills(opening) {
        prompt.push_str("<skills>\n");
        for skill in skills {
            prompt.push_str(&skill_lines(skill, "location"));
        }
        prompt.push_str("</skills>\n");
    }
    if let Some(model) = opening.facts.model {
        prompt.push_str("<model>\n");
        prompt.push_str("id: ");
        prompt.push_str(model.id);
        prompt.push('\n');
        prompt.push_str("name: ");
        prompt.push_str(model.name);
        prompt.push('\n');
        prompt.push_str("provider: ");
        prompt.push_str(model.provider);
        prompt.push('\n');
        prompt.push_str("</model>\n");
    }
    prompt.push_str("<cwd>\n");
    prompt.push_str(&forward_slashes(opening.facts.cwd));
    prompt.push('\n');
    prompt.push_str("</cwd>\n");
    if let Some(text) = append {
        prompt.push_str("<addendum>\n");
        prompt.push_str(&ensure_trailing_newline(text));
        prompt.push_str("</addendum>\n");
    }
    prompt
}

fn lists_skills(opening: &Opening<'_>) -> bool {
    opening
        .facts
        .tools
        .iter()
        .any(|tool| *tool == "read" || *tool == "bash")
}

async fn first_granted_text(
    files: &dyn FileSystem,
    discovery: &InstructionDiscovery<'_>,
    candidates: &[PathBuf],
) -> Result<Option<String>, OpeningError> {
    for candidate in candidates {
        if discovery.trust == InstructionTrust::Untrusted && candidate.starts_with(discovery.workspace) {
            continue;
        }
        if let Some(text) = read_granted_text(files, discovery, candidate).await? {
            return Ok(Some(text));
        }
    }
    Ok(None)
}

async fn collect_skills(
    files: &dyn FileSystem,
    discovery: &InstructionDiscovery<'_>,
    opening: &Opening<'_>,
) -> Result<Vec<ListedSkill>, OpeningError> {
    // A disabled winner still owns its name. Filtering it before selection
    // would expose a different copy of a skill the user turned off.
    let mut listed = BTreeMap::<String, Option<ListedSkill>>::new();
    let mut order = Vec::<String>::new();
    for root in opening.skill_roots {
        if root.origin == InstructionOrigin::Project && discovery.trust == InstructionTrust::Untrusted {
            continue;
        }
        let Some(directory) = granted_landing(files, discovery, &root.directory).await? else {
            continue;
        };
        let children = match files.read_dir(&directory).await {
            Ok(children) => children,
            Err(FsError::NotFound(_)) => continue,
            Err(source) => {
                return Err(InstructionsError::Unreadable {
                    path: root.directory.clone(),
                    source,
                }
                .into());
            }
        };
        for child in children {
            let Some(landing) = granted_landing(files, discovery, &child).await? else {
                continue;
            };
            match files.metadata(&landing).await {
                Ok(metadata) if metadata.is_dir => {}
                Ok(_) | Err(FsError::NotFound(_)) => continue,
                Err(source) => return Err(InstructionsError::Unreadable { path: child, source }.into()),
            }
            let skill_path = child.join("SKILL.md");
            let Some(text) = read_granted_text(files, discovery, &skill_path).await? else {
                continue;
            };
            let parsed = parse_skill(&text, &child);
            let name = parsed.name;
            if !listed.contains_key(&name) {
                order.push(name.clone());
            } else if matches!(opening.collision, SkillCollision::FirstWins) {
                continue;
            }
            let skill = (!parsed.disabled).then_some(ListedSkill {
                name: name.clone(),
                description: parsed.description,
                path: skill_path,
            });
            listed.insert(name, skill);
        }
    }
    Ok(order
        .into_iter()
        .filter_map(|name| listed.remove(&name).flatten())
        .collect())
}

struct ParsedSkill {
    name: String,
    description: String,
    disabled: bool,
}

fn parse_skill(text: &str, directory: &Path) -> ParsedSkill {
    let fallback = directory
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut name = fallback;
    let mut description = String::new();
    let mut disabled = false;
    if let Some(front) = frontmatter(text) {
        for line in front.lines() {
            let Some((key, value)) = line.split_once(':') else {
                continue;
            };
            let value = unquote(value.trim());
            match key.trim() {
                "name" if !value.is_empty() => name = value.to_owned(),
                "description" => description = value.to_owned(),
                "disable-model-invocation" => disabled = is_truthy(value),
                _ => {}
            }
        }
    }
    ParsedSkill {
        name,
        description,
        disabled,
    }
}

fn frontmatter(text: &str) -> Option<&str> {
    let rest = text.strip_prefix("---\n").or_else(|| text.strip_prefix("---\r\n"))?;
    let end = rest.find("\n---")?;
    Some(&rest[..end])
}

fn unquote(value: &str) -> &str {
    value
        .strip_prefix('"')
        .and_then(|inner| inner.strip_suffix('"'))
        .or_else(|| value.strip_prefix('\'').and_then(|inner| inner.strip_suffix('\'')))
        .unwrap_or(value)
}

fn is_truthy(value: &str) -> bool {
    matches!(value.to_ascii_lowercase().as_str(), "true" | "yes" | "1")
}

async fn granted_landing(
    files: &dyn FileSystem,
    discovery: &InstructionDiscovery<'_>,
    path: &Path,
) -> Result<Option<PathBuf>, OpeningError> {
    if !discovery.grant.covers(path) {
        return Ok(None);
    }
    let canonical = match files.canonicalize(path).await {
        Ok(landing) => landing,
        Err(FsError::NotFound(_)) => return Ok(None),
        Err(source) => {
            return Err(InstructionsError::Unreadable {
                path: path.to_path_buf(),
                source,
            }
            .into());
        }
    };
    if !discovery.grant.covers(&canonical) {
        return Ok(None);
    }
    if discovery.trust == InstructionTrust::Untrusted && canonical.starts_with(discovery.workspace) {
        return Ok(None);
    }
    Ok(Some(canonical))
}

async fn read_granted_text(
    files: &dyn FileSystem,
    discovery: &InstructionDiscovery<'_>,
    path: &Path,
) -> Result<Option<String>, OpeningError> {
    let Some(canonical) = granted_landing(files, discovery, path).await? else {
        return Ok(None);
    };
    match files.read_to_string(&canonical).await {
        Ok(text) => Ok(Some(text)),
        Err(FsError::NotFound(_)) => Ok(None),
        Err(FsError::NotUtf8(_)) => Err(InstructionsError::NotUtf8(path.to_path_buf()).into()),
        Err(source) => Err(InstructionsError::Unreadable {
            path: path.to_path_buf(),
            source,
        }
        .into()),
    }
}

fn forward_slashes(path: &Path) -> String {
    path.display().to_string().replace('\\', "/")
}
