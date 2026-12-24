//! What loading a skill produced, and what has to be said alongside it.
//!
//! The discovery warning is also told to the model, in one marker line, because
//! the model is the one deciding whether to reach for another skill and has no
//! other way to learn that the catalog it was shown is short.

use std::collections::HashSet;
use std::path::Path;

use trogonai_harness_config::context_limits::EMERGENCY_CEILING_BYTES;
use trogonai_harness_host::Tracer;
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_text::boundary::prefix_by_bytes;
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::model_output::ModelOutput;
use trogonai_harness_types::{NoticeTone, SemanticNotice, ToolName};

use crate::authority::SymlinkAuthorities;
use crate::diagnostic::{SkillDiagnostic, SkillDiagnosticScope, diagnostic_summary, trace_diagnostics};
use crate::discovery::{SkillCandidateOpening, open_validated_skill_candidate_with_authorities};
use crate::invocation_error::{ambiguous_skill, exact_skill_not_found, missing_skill, skill_location_mismatch};
use crate::reference::{ExplicitSelection, collect_explicit_skill_selections};
use crate::skill::{Skill, SkillResolution, resolve_skill};
use crate::skill_host::{SkillDirectory, SkillHost};

mod constants;
pub use constants::DISCOVERY_MODEL_NOTICE;

/// The text one load produced, and the notices that qualify it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillOutput {
    /// What the model reads.
    pub model_output: String,
    /// What the person is told about a limit this load ran into.
    pub notice: Option<String>,
    /// What the person is told about what discovery could not read.
    pub diagnostic_notice: Option<String>,
    /// The file this load read, when it read one whole enough to digest.
    pub loaded_file: Option<LoadedSkillFile>,
}

/// One skill file a load read, named by where it is and what it held.
///
/// This is provenance, not authority: it lets two runs be compared to say
/// which skill file changed between them, and grants nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedSkillFile {
    /// The skill the file belongs to.
    pub skill: String,
    /// Where the file was read from.
    pub path: std::path::PathBuf,
    /// SHA-256 of every byte of the file as it was read.
    pub content_hash: trogonai_harness_types::ContentHash,
}

/// Whether the skill loaded, carrying the same output either way.
///
/// A refusal is still text the model receives, so both arms carry the same
/// shape; the difference is what the caller records, not what it sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillExecution {
    /// The skill loaded.
    Loaded(SkillOutput),
    /// The skill did not load, and this says why.
    Failure(SkillOutput),
}

impl SkillExecution {
    /// The text the model reads.
    #[must_use]
    pub fn model_output(&self) -> &str {
        match self {
            Self::Loaded(output) | Self::Failure(output) => &output.model_output,
        }
    }

    /// What the person is told about a limit this load ran into.
    #[must_use]
    pub fn context_notice(&self) -> Option<&str> {
        match self {
            Self::Loaded(output) | Self::Failure(output) => output.notice.as_deref(),
        }
    }

    /// What the person is told about what discovery could not read.
    #[must_use]
    pub fn diagnostic_notice(&self) -> Option<&str> {
        match self {
            Self::Loaded(output) | Self::Failure(output) => output.diagnostic_notice.as_deref(),
        }
    }

    /// Takes the model output, dropping the notices that were for the person.
    #[must_use]
    pub fn into_model_output(self) -> String {
        match self {
            Self::Loaded(output) | Self::Failure(output) => output.model_output,
        }
    }

    /// The file a successful load read. A refusal read nothing to name.
    #[must_use]
    pub fn loaded_file(&self) -> Option<&LoadedSkillFile> {
        match self {
            Self::Loaded(output) => output.loaded_file.as_ref(),
            Self::Failure(_) => None,
        }
    }

    /// Records the file a load read.
    #[must_use]
    pub fn with_loaded_file(mut self, file: Option<LoadedSkillFile>) -> Self {
        if let Self::Loaded(output) = &mut self {
            output.loaded_file = file;
        }
        self
    }

    fn output_mut(&mut self) -> &mut SkillOutput {
        match self {
            Self::Loaded(output) | Self::Failure(output) => output,
        }
    }
}

/// A refusal whose reason is worth telling the person as well as the model.
///
/// A context limit is not the skill's fault and not the model's; somebody has
/// to know which flag raises it, and the model cannot act on that.
#[must_use]
pub fn context_limit_failure(model_output: String) -> SkillExecution {
    SkillExecution::Failure(SkillOutput {
        notice: Some(model_output.clone()),
        model_output,
        diagnostic_notice: None,
        loaded_file: None,
    })
}

/// What the person is told about a discovery that came back incomplete.
///
/// `additional` is a diagnostic this load produced itself, which belongs in the
/// same sentence as the ones discovery already had rather than in a second one.
#[must_use]
pub fn discovery_notice(
    diagnostics: &[SkillDiagnostic],
    additional: Option<SkillDiagnostic>,
    trace_log_path: Option<&Path>,
) -> Option<String> {
    let Some(extra) = additional else {
        return diagnostic_summary(diagnostics, trace_log_path);
    };
    let mut combined = diagnostics.to_vec();
    combined.push(extra);
    diagnostic_summary(&combined, trace_log_path)
}

/// How much of the cap the skill's own text may use.
///
/// The marker line is part of what the model receives, so it is charged against
/// the cap rather than added on top of one that was already met.
#[must_use]
pub fn primary_budget(limit: OutputLimit, include_discovery_notice: bool) -> OutputLimit {
    if !include_discovery_notice {
        return limit;
    }
    OutputLimit {
        max_bytes: limit.max_bytes - DISCOVERY_MODEL_NOTICE.len().min(limit.max_bytes),
    }
}

/// Prefixes the model's copy with the discovery marker and keeps the notice.
///
/// Nothing happens without a notice to attach, so a complete discovery costs a
/// load nothing. With one, the marker goes first: a cap tight enough to cut
/// into the skill's text would otherwise cut off the warning about the catalog
/// instead, which is the one line the model cannot recover any other way.
#[must_use]
pub fn attach_discovery_notice(
    result: SkillExecution,
    additional: Option<String>,
    limit: Option<OutputLimit>,
) -> SkillExecution {
    let Some(notice) = additional else {
        return result;
    };
    let mut result = result;
    let output = result.output_mut();

    output.model_output = match limit {
        None => format!("{DISCOVERY_MODEL_NOTICE}{}", output.model_output),
        Some(limit) => {
            let marker = prefix_by_bytes(DISCOVERY_MODEL_NOTICE, limit.max_bytes);
            let budget = primary_budget(limit, true);
            let tool = const { ToolName::from_static("skill") };
            let prepared = ModelOutput::prepare(&tool, &output.model_output, budget)
                .as_str()
                .to_owned();
            format!("{marker}{}", prefix_by_bytes(&prepared, budget.max_bytes))
        }
    };
    output.diagnostic_notice = Some(notice);
    result
}

/// The skills one invocation may reach, borrowed from a discovery.
///
/// The diagnostics travel with the skills because a load out of an incomplete
/// catalog has to be able to say so, and a catalog handed over without them
/// leaves the caller unable to tell an absent skill from an unreadable one.
#[derive(Debug, Clone, Copy, Default)]
pub struct Catalog<'a> {
    /// What discovery found.
    pub skills: &'a [Skill],
    /// What discovery could not read.
    pub diagnostics: &'a [SkillDiagnostic],
}

/// A skill named outright rather than matched out of the prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExplicitBinding<'a> {
    /// The name the caller used.
    pub name: &'a str,
    /// Where the caller says it lives.
    pub path: &'a Path,
}

/// The prompt section for everything this query loads outright.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExplicitPromptSection {
    /// The section to splice into the prompt. Empty when nothing loaded.
    pub text: String,
    /// What the person is told about limits these loads ran into.
    pub notice: Option<String>,
    /// What the person is told about what discovery could not read.
    pub diagnostic_notice: Option<String>,
    /// The compact status of all requested skill loads.
    pub load_notice: Option<SemanticNotice>,
    /// Full failure details for the expanded transcript.
    pub load_details: Option<String>,
}

/// One row in the explicit-load plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlannedSkill<'a> {
    /// A skill to read at a known location.
    Bound(ExplicitBinding<'a>),
    /// A name the prompt named without saying which root it meant.
    Ambiguous(&'a str),
}

/// Which skills this query loads, in the order they will be loaded.
///
/// What the caller named comes before what the prompt matched, because the
/// caller asked for it by name and the match is a guess. A location loads once
/// however many ways it was reached: the same skill twice in one prompt is the
/// same text twice, and the second copy costs context without adding anything.
#[must_use]
pub fn explicit_binding_plan<'a>(
    skills: &'a [Skill],
    prompt: &str,
    bindings: &[ExplicitBinding<'a>],
) -> Vec<ExplicitBinding<'a>> {
    planned_explicit_bindings(skills, prompt, bindings)
        .into_iter()
        .filter_map(|entry| match entry {
            PlannedSkill::Bound(binding) => Some(binding),
            PlannedSkill::Ambiguous(_) => None,
        })
        .collect()
}

/// The explicit-load plan, including ambiguous names the prompt reached.
#[must_use]
pub fn planned_explicit_bindings<'a>(
    skills: &'a [Skill],
    prompt: &str,
    bindings: &[ExplicitBinding<'a>],
) -> Vec<PlannedSkill<'a>> {
    let selections = collect_explicit_skill_selections(prompt, skills);

    let mut loaded_paths: HashSet<&Path> = HashSet::new();
    let mut plan = Vec::with_capacity(bindings.len() + selections.len());
    for binding in bindings {
        if loaded_paths.insert(binding.path) {
            plan.push(PlannedSkill::Bound(*binding));
        }
    }
    for selection in selections {
        match selection {
            ExplicitSelection::Skill(index) => {
                let skill = &skills[index];
                if loaded_paths.insert(skill.path()) {
                    plan.push(PlannedSkill::Bound(ExplicitBinding {
                        name: skill.name().as_str(),
                        path: skill.path(),
                    }));
                }
            }
            ExplicitSelection::Ambiguous(name) => {
                let explicitly_bound = bindings.iter().any(|binding| binding.name.eq_ignore_ascii_case(name));
                if !explicitly_bound {
                    plan.push(PlannedSkill::Ambiguous(name));
                }
            }
        }
    }
    plan
}

/// Everything this query loads outright, as one section of the prompt.
///
/// `load` reads one skill; it is a parameter because reading needs a host and
/// assembling does not, and the assembly is what has to be got right: a load
/// that failed still contributes its refusal to the section, so the model is
/// told the skill it asked for is unavailable rather than left to infer it from
/// silence.
///
/// Notices accumulate one per line. The discovery warning does not: it says the
/// same thing about the same catalog however many skills were loaded from it,
/// so only the first is kept.
pub fn explicit_prompt_section<'a>(
    catalog: Catalog<'a>,
    prompt: &str,
    bindings: &[ExplicitBinding<'a>],
    mut load: impl FnMut(&str, &Path) -> SkillExecution,
) -> ExplicitPromptSection {
    let plan = planned_explicit_bindings(catalog.skills, prompt, bindings);
    if plan.is_empty() {
        return ExplicitPromptSection::default();
    }

    let mut text = String::from(
        "Explicitly invoked skill content for this query:\n\
         Use every successfully loaded skill for this query. Report blocked or ambiguous requests.\n\
         Follow each skill's complete instructions and required resources before substantive work.\n\
         If a skill cannot be followed, state the blocker instead of silently substituting another workflow.\n",
    );
    let mut notices = String::new();
    let mut diagnostic_notice: Option<String> = None;
    let mut load_rows = String::new();
    let mut load_details = String::new();
    let mut loaded = 0usize;
    let request_count = plan.len();

    for (index, entry) in plan.into_iter().enumerate() {
        load_rows.push_str(if index + 1 == request_count { "\n└ " } else { "\n├ " });
        match entry {
            PlannedSkill::Bound(binding) => {
                let result = load(binding.name, binding.path);
                text.push_str(result.model_output());
                text.push('\n');
                if let Some(notice) = result.context_notice() {
                    push_notice_line(&mut notices, notice);
                }
                if let Some(notice) = result.diagnostic_notice()
                    && diagnostic_notice.is_none()
                {
                    let mut first = String::new();
                    push_notice_line(&mut first, notice);
                    diagnostic_notice = Some(first);
                }

                let failure = match &result {
                    SkillExecution::Loaded(output) if complete_skill_output(output) => None,
                    SkillExecution::Loaded(_) => Some("Complete instructions were not loaded."),
                    SkillExecution::Failure(output) => Some(output.model_output.as_str()),
                };
                if let Some(detail) = failure {
                    append_explicit_load_row(&mut load_details, binding.name, Some(detail));
                    load_details.push('\n');
                    append_explicit_load_row(&mut load_rows, binding.name, Some(""));
                } else {
                    loaded += 1;
                    append_explicit_load_row(&mut load_rows, binding.name, None);
                }
            }
            PlannedSkill::Ambiguous(name) => {
                let failure = ambiguous_skill(catalog.skills, name, OutputLimit { max_bytes: 4096 });
                text.push_str(&failure);
                text.push('\n');
                append_explicit_load_row(&mut load_rows, name, Some("ambiguous name"));
                append_explicit_load_row(&mut load_details, name, Some(&failure));
                load_details.push('\n');
            }
        }
    }

    let failed = request_count - loaded;
    let summary = if failed == 0 {
        format!(
            "{loaded} requested skill{} loaded{load_rows}",
            if loaded == 1 { "" } else { "s" },
        )
    } else {
        format!("Requested skills · {loaded} loaded · {failed} failed (ctrl+o for details){load_rows}")
    };
    ExplicitPromptSection {
        text,
        notice: (!notices.is_empty()).then_some(notices),
        diagnostic_notice,
        load_notice: Some(SemanticNotice::new(
            "",
            if failed == 0 {
                NoticeTone::Neutral
            } else {
                NoticeTone::Warning
            },
            summary,
        )),
        load_details: (!load_details.is_empty()).then_some(load_details),
    }
}

/// One row in the explicit-load summary the person reads.
///
/// Names and failure text came out of the model's own message, so they are
/// sanitized and terminal-encoded before they reach a status line.
pub fn append_explicit_load_row(out: &mut String, name: &str, failure: Option<&str>) {
    let row = match failure {
        Some(detail) if !detail.is_empty() => format!("Could not load {name}: {detail}"),
        Some(_) => format!("Could not load {name}"),
        None => format!("Loaded skill {name}"),
    };
    let tool = const { ToolName::from_static("skill") };
    let prepared = ModelOutput::prepare(
        &tool,
        &row,
        OutputLimit {
            max_bytes: EMERGENCY_CEILING_BYTES,
        },
    )
    .as_str()
    .to_owned();
    let safe = TerminalSafe::encode(prepared.as_bytes(), EMERGENCY_CEILING_BYTES);
    out.push_str(safe.as_str());
}

/// Adds one notice, ending the line it did not end itself.
fn push_notice_line(out: &mut String, notice: &str) {
    out.push_str(notice);
    if !notice.ends_with('\n') {
        out.push('\n');
    }
}

/// Whether a load carries the whole-resource envelope produced by this crate.
fn complete_skill_output(output: &SkillOutput) -> bool {
    let content = output
        .model_output
        .strip_prefix(DISCOVERY_MODEL_NOTICE)
        .unwrap_or(&output.model_output);
    content
        .split_once('\n')
        .is_some_and(|(header, _)| header.starts_with("<skill_content ") && header.ends_with(" complete=\"true\">"))
}

/// What resolving a requested skill, and checking it is still there, came to.
#[derive(Debug)]
pub enum SkillLoad<'a> {
    /// The skill is where the catalog said; read its resource from here.
    Read(SkillLoadTarget<'a>),
    /// There is nothing to read, and this is what the model is told instead.
    Refused(SkillExecution),
}

/// A skill that survived revalidation, ready to be read.
#[derive(Debug)]
pub struct SkillLoadTarget<'a> {
    /// The catalog entry that answered.
    pub skill: &'a Skill,
    /// Where it lives now, which is where its resources are read from.
    pub directory: SkillDirectory,
    /// What the person is told about the catalog once the read is done.
    pub discovery_notice: Option<String>,
}

/// Which skill a name and an optional location mean, if any still exists.
///
/// The catalog is a snapshot, so a name resolving inside it proves nothing
/// about the disk; the skill is opened again before it is read, and a skill
/// that has since gone, changed name, or become unreadable is refused exactly
/// as a name nobody advertised would be. What the model gets back cannot
/// distinguish the two, and should not: either way the answer is to read the
/// catalog again.
///
/// A skill that went unreadable is also a diagnostic, and it joins whatever
/// discovery already had to say, because both are the same fact about the same
/// catalog and the person should hear it once.
pub async fn plan_skill_load<'a>(
    host: SkillHost<'_>,
    tracer: &Tracer,
    catalog: Catalog<'a>,
    authorities: &SymlinkAuthorities,
    name: &str,
    location: Option<&Path>,
    max_tool_result_bytes: Option<OutputLimit>,
) -> SkillLoad<'a> {
    let resolution = resolve_skill(catalog.skills, name, location);
    let opening = match resolution {
        SkillResolution::Found(skill) => {
            Some(open_validated_skill_candidate_with_authorities(host, skill, authorities).await)
        }
        _ => None,
    };

    let current_diagnostic = match (resolution, &opening) {
        (SkillResolution::Found(skill), Some(SkillCandidateOpening::Skipped(cause))) => Some(SkillDiagnostic::new(
            skill.path(),
            skill.source(),
            SkillDiagnosticScope::Candidate,
            *cause,
        )),
        _ => None,
    };
    if let Some(diagnostic) = &current_diagnostic {
        trace_diagnostics(tracer, "skill_invocation", std::slice::from_ref(diagnostic));
    }

    let notice = discovery_notice(catalog.diagnostics, current_diagnostic, tracer.log_path());
    let budget = refusal_budget(max_tool_result_bytes, notice.is_some());
    let located = location.map(|path| path.to_string_lossy().into_owned());

    let mismatch = |located: &Option<String>| match located {
        Some(location) => skill_location_mismatch(name, location, budget),
        None => missing_skill(name, budget),
    };
    let absent = |located: &Option<String>| match located {
        Some(location) => exact_skill_not_found(name, location, budget),
        None => missing_skill(name, budget),
    };

    let refusal = match resolution {
        SkillResolution::Found(skill) => match opening {
            Some(SkillCandidateOpening::Current { directory, .. }) => {
                return SkillLoad::Read(SkillLoadTarget {
                    skill,
                    directory,
                    discovery_notice: notice,
                });
            }
            Some(SkillCandidateOpening::NameMismatch) => mismatch(&located),
            _ => absent(&located),
        },
        SkillResolution::AmbiguousName => ambiguous_skill(catalog.skills, name, budget),
        SkillResolution::NameLocationMismatch => mismatch(&located),
        SkillResolution::NotFound => absent(&located),
    };

    SkillLoad::Refused(attach_discovery_notice(
        SkillExecution::Failure(SkillOutput {
            model_output: refusal,
            ..SkillOutput::default()
        }),
        notice,
        max_tool_result_bytes,
    ))
}

/// What a refusal may use of the tool-result cap, when there is one.
///
/// A caller with no cap is not building for one: the message says everything it
/// has to say, and whoever forwards it decides what fits.
fn refusal_budget(max_tool_result_bytes: Option<OutputLimit>, has_notice: bool) -> OutputLimit {
    match max_tool_result_bytes {
        Some(limit) => primary_budget(limit, has_notice),
        None => OutputLimit { max_bytes: usize::MAX },
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "invocation_explicit_tests.rs"]
mod explicit_tests;

#[cfg(test)]
#[path = "invocation_load_tests.rs"]
mod load_tests;
