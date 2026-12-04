//! The project's own instructions, found by looking for them.
//!
//! The search is bounded in three places, and each bound is something the model
//! is told rather than something that silently happens: a rule file longer than
//! its limit is truncated with a marker, more candidates than may be selected
//! leaves the rest recorded as omissions, and a whole set of rules larger than
//! the total limit keeps the global rule and the nearest one and says which
//! sources went. What could not be read is reported the same way, with a repair
//! for each reason, because a rule file that is there and silently ignored is
//! the failure a person cannot see.

use std::cmp::Ordering;
use std::fmt::Write as _;
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use sha2::{Digest, Sha256};
use trogonai_harness_config::reconstruction_budget::{ReconstructionAdmission, ReconstructionBudget};
use trogonai_harness_config::{EMERGENCY_CEILING_BYTES, Limits as ContextLimits, Name, Resolved};
use trogonai_harness_contracts::TargetEntryKind;
use trogonai_harness_host::Host;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host::fs::{FileSystem, FsError};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_permissions::CommandShellSource;
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_text::boundary::{line_safe_prefix, prefix_by_bytes};
use trogonai_harness_text::{ModelBody, ModelScalar, Utf8Validator, write_escaped};
use trogonai_harness_types::Message;
use trogonai_harness_types::path::path_inside;

use crate::context_contract::{
    ContextOmissionInput, ContextOmissionSummary, ContextOmissionSummaryBuilder, ContextProvider, InitialContextInput,
    Interactivity, LaterContextInput, OmissionReason, ProviderContext, ProviderLimits, StaticContextInput,
    TransientContextInput,
};
use crate::context_rule_report::reports;
use crate::runtime_context::{
    append_focused_verification_context, append_static, append_workspace_access_context, permission_mode_context,
};
use crate::tool_preparation::ApplicableTarget;
use crate::turn_context::turn_context_fragment_for_host;

use crate::constants::{
    NONINTERACTIVE_GUIDANCE, OMISSION_SOURCE_PREFIX_BYTES, PROJECT_CONTEXT_TRACE_SCOPE, PROJECT_INSTRUCTION_GUIDANCE,
    RETAINED_OMISSION_COUNT, RULE_FILE_NAME, RULE_VALIDATION_WINDOW_BYTES, TRIM_CHARS, WRITE_INTO_STRING_CANNOT_FAIL,
};

/// Where a rule file was found relative to what the turn is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CandidateClass {
    /// Above the workspace, between it and home.
    Ancestor,
    /// At or above something the turn named, inside the workspace.
    Target,
}

/// A rule file that might apply, before anyone has tried to read it.
#[derive(Debug, Clone)]
struct RuleCandidate {
    /// The rule file itself.
    source: String,
    /// The directory whose rules these are.
    scope: String,
    /// Which direction it was found from.
    class: CandidateClass,
    /// What it said, once it has been read.
    body: Option<String>,
    /// How long the file was before any truncation.
    observed_bytes: usize,
    /// How far the nearest thing the turn is about sits below `scope`.
    distance: usize,
}

/// A rule file that was read and had something in it.
#[derive(Debug, Clone)]
struct LoadedRule {
    /// The rule file itself.
    source: String,
    /// What it said, trimmed and truncated to the limit.
    body: String,
    /// How long the file was before any truncation.
    observed_bytes: usize,
}

/// The usable part of a rule file, and how long the file really was.
#[derive(Debug, Clone)]
struct RuleBody {
    /// What it said, trimmed and truncated to the limit.
    text: String,
    /// How long the file was before any truncation.
    observed_bytes: usize,
}

/// Where one rule ended up in the rendered text.
///
/// The offsets are what makes the total cap able to drop whole rules rather than
/// cutting the text at a byte: a rule is kept or it is not, and either way the
/// markup around it stays closed.
#[derive(Debug, Clone)]
struct RenderedRule {
    /// The rule file this came from.
    source: String,
    /// Where its section starts.
    start: usize,
    /// Where its section, and any truncation marker, ends.
    end: usize,
    /// Whether this is the rule from the person's home directory.
    is_global: bool,
    /// Semantic scope captured during discovery.
    scope: InstructionScopeMetadata,
    /// Source bytes before the per-file cap.
    observed_bytes: usize,
    /// Rule-body bytes included before markup.
    included_bytes: usize,
    /// Whether the per-file cap cut it, as the marker the model sees says.
    truncated: bool,
}

struct CappedInstructions {
    text: String,
    retained_rules: Vec<RenderedRule>,
}

/// Structured scope for one included project instruction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstructionScopeMetadata {
    /// The user's profile-wide rule.
    Global,
    /// A rule above the workspace, with the nearest parent at distance one.
    Ancestor(u32),
    /// The primary workspace rule.
    Workspace,
    /// A nested rule applying below this workspace-relative directory.
    Subtree(String),
}

/// Provenance captured while rendering one instruction selection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncludedInstructionMetadata {
    /// Native source path retained only inside the host adapter.
    pub source: String,
    /// Semantic applicability of the rule.
    pub scope: InstructionScopeMetadata,
    /// Digest of the exact rendered section.
    pub content_revision: [u8; 32],
    /// Start byte in the exact model-visible selection.
    pub start_byte: usize,
    /// End byte in the exact model-visible selection.
    pub end_byte: usize,
    /// Bytes of the file's own text in the section, without the markup
    /// around it.
    pub included_bytes: usize,
}

/// One source whose body was bounded before delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionTruncationMetadata {
    /// Native source path retained only inside the host adapter.
    pub source: String,
    /// Bytes present before bounding.
    pub observed_bytes: usize,
    /// Rule-body bytes retained.
    pub included_bytes: usize,
}

/// Native selection plus structured metadata captured during discovery.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StructuredProviderContext {
    /// The existing provider contract consumed by native callers.
    pub context: ProviderContext,
    /// Sources actually present in the final model-visible text.
    pub included: Vec<IncludedInstructionMetadata>,
    /// Discovery omissions retained individually.
    pub omissions: Vec<ContextOmissionInput>,
    /// Sources bounded per file and still included.
    pub truncations: Vec<InstructionTruncationMetadata>,
    /// Home as the provider resolved it, which sources under home are
    /// spelled from; the configured spelling differs when a parent is a link.
    pub home_root: Option<String>,
}

/// What came of trying to read one rule file.
#[derive(Debug, Clone)]
enum RuleLoad {
    /// Nothing is there, which is the ordinary case for most directories.
    Missing,
    /// Something is there and it is empty, which says nothing.
    Blank,
    /// Something is there and it said this.
    Body(RuleBody),
    /// Something is there and it will not be used, for this reason.
    Omitted(OmissionReason),
}

/// What one search is over.
#[derive(Debug, Clone, Copy)]
struct SelectionOptions<'input> {
    /// The project.
    workspace_root: &'input Path,
    /// The entries this search is about.
    targets: &'input [ApplicableTarget],
    /// What the model has already been shown.
    delivered_sources: &'input [String],
    /// Which places have already been looked at.
    evaluated_endpoints: &'input [String],
    /// What the caller had already decided to leave out.
    initial_omissions: &'input [ContextOmissionInput],
    /// A summary of omissions from somewhere else, to be carried along.
    initial_omission_summary: Option<ContextOmissionSummary>,
    /// Where the person's own rules live, when the host would say.
    home: Option<&'input str>,
    profile: Option<&'input trogonai_harness_types::Profile>,
    /// Whether this is the one gather before a turn.
    initial: bool,
    /// The byte ceilings in force.
    context_limits: &'input ContextLimits,
    /// Whether rule reads should charge a reconstruction budget.
    bounded_reconstruction: bool,
}

/// Everything one search accumulates.
#[derive(Debug, Default)]
struct SelectionScratch {
    /// The rule files that might apply.
    candidates: Vec<RuleCandidate>,
    /// The places distance is measured to.
    ranking_endpoints: Vec<String>,
    /// The rule files whose contents are going to the model.
    delivered_sources: Vec<String>,
    /// The places that were looked at, whether or not they had rules.
    evaluated_endpoints: Vec<String>,
    /// What was left out, one by one, up to the retained count.
    omissions: Vec<ContextOmissionInput>,
    /// What a person is told about the search itself.
    notices: Vec<String>,
    /// What was left out past the retained count.
    omission_summary: ContextOmissionSummaryBuilder,
    /// How much bounded reconstruction work has been admitted so far.
    work_budget: Option<ReconstructionBudget>,
}

impl SelectionScratch {
    /// Records a rule file whose contents are going to the model.
    fn add_delivered(&mut self, source: &str) {
        if !contains_string(&self.delivered_sources, source) {
            self.delivered_sources.push(source.to_owned());
        }
    }

    /// Records a place that was looked at.
    fn add_evaluated(&mut self, endpoint: &str) {
        if !contains_string(&self.evaluated_endpoints, endpoint) {
            self.evaluated_endpoints.push(endpoint.to_owned());
        }
    }

    /// Records a place distance is measured to.
    fn add_ranking_endpoint(&mut self, endpoint: &str) {
        if !contains_string(&self.ranking_endpoints, endpoint) {
            self.ranking_endpoints.push(endpoint.to_owned());
        }
    }

    /// Records one thing left out, and tells the person why unless it is the
    /// one reason that is not theirs to repair.
    fn add_omission(&mut self, tracer: &Tracer, source: &str, reason: OmissionReason) {
        if self
            .omissions
            .iter()
            .any(|omission| omission.reason == reason && omission.source == source)
        {
            return;
        }
        if self.omissions.len() == RETAINED_OMISSION_COUNT {
            self.omission_summary.add(source, reason);
            return;
        }
        self.omissions.push(ContextOmissionInput {
            source: source.to_owned(),
            reason,
        });
        log_bounded_omission(tracer, reason, source);
        if reason == OmissionReason::HomeOutsideWorkspace {
            return;
        }

        let mut notice = String::new();
        write!(
            notice,
            "[context] project instructions action=omitted reason={} source=\"",
            reason.label()
        )
        .expect(WRITE_INTO_STRING_CANNOT_FAIL);
        let source_truncated = write_bounded_omission_source(&mut notice, source);
        notice.push('"');
        if source_truncated {
            write!(
                notice,
                " source_bytes={} source_sha256={}",
                source.len(),
                omission_source_digest(source)
            )
            .expect(WRITE_INTO_STRING_CANNOT_FAIL);
        }
        notice.push_str("; repair=");
        write_omission_repair(&mut notice, reason);
        self.notices.push(notice);
    }
}

/// The provider that looks for a project's own instructions.
pub struct DefaultContextProvider {
    /// Everything outside the process this provider has to reach.
    host: Arc<Host>,
    /// What the machine says about itself, for the turn's opening block.
    environment: Arc<dyn Environment>,
    /// Where the omission trace goes.
    tracer: Arc<Tracer>,
    /// The platform whose sandbox the model is told about.
    #[expect(dead_code, reason = "retained for the provider configuration API")]
    target_os: TargetOs,
    /// Where the person's own rules live, when the host would say.
    home: Option<String>,
    /// The shell commands run in, so the model is told the same one.
    command_shell: Option<Arc<dyn CommandShellSource>>,
}

impl std::fmt::Debug for DefaultContextProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DefaultContextProvider")
            .field("home", &self.home)
            .finish_non_exhaustive()
    }
}

impl DefaultContextProvider {
    /// A provider reading rule files through `host`, below `home`.
    #[must_use]
    pub fn new(
        host: Arc<Host>,
        environment: Arc<dyn Environment>,
        tracer: Arc<Tracer>,
        target_os: TargetOs,
        home: Option<String>,
    ) -> Self {
        Self {
            host,
            environment,
            tracer,
            target_os,
            home,
            command_shell: None,
        }
    }

    /// Reports the shell `source` settles instead of the one `SHELL` names.
    #[must_use]
    pub fn with_command_shell(mut self, source: Arc<dyn CommandShellSource>) -> Self {
        self.command_shell = Some(source);
        self
    }

    /// What this provider is called wherever what it produced is recorded.
    pub const ID: &'static str = "builtin.default_context";

    /// Gathers the initial selection with provenance captured by discovery.
    pub async fn gather_structured(&self, input: &InitialContextInput<'_>) -> StructuredProviderContext {
        select_project_context(
            self.host.files(),
            &self.tracer,
            &SelectionOptions {
                workspace_root: input.workspace_root,
                targets: input.targets,
                delivered_sources: &[],
                evaluated_endpoints: &[],
                initial_omissions: input.omissions,
                initial_omission_summary: input.omission_summary,
                home: self.home.as_deref(),
                profile: self.host.profile().filter(|profile| {
                    self.home
                        .as_ref()
                        .is_none_or(|home| **profile != trogonai_harness_types::Profile::in_home(home))
                }),
                initial: true,
                context_limits: input.context_limits,
                bounded_reconstruction: input.bounded_reconstruction,
            },
        )
        .await
    }

    /// Selects later target rules with provenance captured by discovery.
    pub async fn select_structured(&self, input: &LaterContextInput<'_>) -> StructuredProviderContext {
        let mut gathered = select_project_context(
            self.host.files(),
            &self.tracer,
            &SelectionOptions {
                workspace_root: input.workspace_root,
                targets: input.targets,
                delivered_sources: &[],
                evaluated_endpoints: &[],
                initial_omissions: &[],
                initial_omission_summary: None,
                home: None,
                profile: None,
                initial: false,
                context_limits: input.context_limits,
                bounded_reconstruction: false,
            },
        )
        .await;
        for stamp in input.prior_revisions.iter().chain(input.delivered_revisions) {
            let source = Path::new(&stamp.source);
            let relevant = source.starts_with(input.workspace_root)
                && source.parent().is_some_and(|scope| {
                    input
                        .targets
                        .iter()
                        .any(|target| Path::new(&target.path).starts_with(scope))
                });
            if relevant
                && matches!(self.host.files().metadata(source).await, Err(FsError::NotFound(_)))
                && !gathered.context.unavailable_sources.contains(stamp)
            {
                gathered.context.unavailable_sources.push(stamp.clone());
            }
        }
        gathered
    }
}

#[async_trait]
impl ContextProvider for DefaultContextProvider {
    fn id(&self) -> &str {
        Self::ID
    }

    async fn gather_project_context(&self, input: &InitialContextInput<'_>) -> ProviderContext {
        let gathered = self.gather_structured(input).await;
        let rule_reports = reports(&gathered, None, input.workspace_root, self.home.as_deref());
        ProviderContext {
            rule_reports,
            ..gathered.context
        }
    }

    async fn select_applicable_project_context(&self, input: &LaterContextInput<'_>) -> ProviderContext {
        let mut gathered = self.select_structured(input).await;
        drop_already_delivered(&mut gathered, input);
        let rule_reports = reports(
            &gathered,
            Some(&gathered.context.delivered_sources),
            input.workspace_root,
            self.home.as_deref(),
        );
        ProviderContext {
            rule_reports,
            ..gathered.context
        }
    }

    fn append_static(&self, input: &StaticContextInput<'_>, messages: &mut Vec<Message>) {
        messages.push(Message::system(
            trogonai_harness_types::context_note::CONTEXT_NOTE_GUIDANCE,
        ));
        append_static(input.project_context, messages);
    }

    async fn append_transient(&self, input: &TransientContextInput<'_>, messages: &mut Vec<Message>) {
        let command_shell = match &self.command_shell {
            Some(source) => Some(source.command_shell().await),
            None => None,
        };
        let turn_context = turn_context_fragment_for_host(
            &self.host,
            self.environment.as_ref(),
            command_shell.as_ref(),
            input.workspace_root,
            input.host_workspace,
        )
        .await;
        messages.push(Message::system(match input.interactivity {
            Interactivity::Interactive => turn_context,
            Interactivity::Noninteractive => format!("{turn_context}\n{NONINTERACTIVE_GUIDANCE}"),
        }));
        append_workspace_access_context(input.access_scope, messages);
        messages.push(Message::system(
            permission_mode_context(input.permission_mode).to_owned(),
        ));
        if input.stale_shell_handles {
            messages.push(Message::ContextNote {
                note: trogonai_harness_types::context_note::ContextNote {
                    kind: trogonai_harness_types::context_note::ContextNoteKind::StaleShellHandles,
                    sources: Vec::new(),
                    text: crate::runtime_context::STALE_SHELL_HANDLES_CONTEXT.to_owned(),
                },
            });
        }
        append_focused_verification_context(input.tracker, messages);
    }
}

/// Leaves out of a later selection the rules the turn has already been shown,
/// keeping the selection whole when it carries omissions to report.
fn drop_already_delivered(gathered: &mut StructuredProviderContext, input: &LaterContextInput<'_>) {
    let Some(text) = gathered.context.content.as_ref() else {
        return;
    };
    let retained: Vec<_> = gathered
        .included
        .iter()
        .filter(|rule| {
            let revision = trogonai_harness_types::hash::ContentHash::from_bytes(rule.content_revision);
            !input
                .delivered_revisions
                .iter()
                .any(|stamp| stamp.source == rule.source && stamp.revision == revision)
        })
        .collect();
    // A rule dropped for the total limit is recorded for telemetry only; the
    // limit marker already told the model, so it is nothing new to deliver.
    let nothing_new_left_out = gathered
        .omissions
        .iter()
        .all(|omission| omission.reason == OmissionReason::TotalLimit);
    if !gathered.included.is_empty() && retained.is_empty() && nothing_new_left_out {
        gathered.context.content = None;
        gathered.context.source_stamps.clear();
        gathered.context.delivered_sources.clear();
        return;
    }
    if retained.len() != gathered.included.len() {
        gathered.context.content = Some(
            retained
                .iter()
                .map(|rule| &text[rule.start_byte..rule.end_byte])
                .collect::<Vec<_>>()
                .join("\n"),
        );
        gathered
            .context
            .source_stamps
            .retain(|stamp| retained.iter().any(|rule| rule.source == stamp.source));
        gathered
            .context
            .delivered_sources
            .retain(|source| retained.iter().any(|rule| rule.source == *source));
    }
}

/// Runs one search and renders what it found.
async fn select_project_context(
    files: &dyn FileSystem,
    tracer: &Tracer,
    options: &SelectionOptions<'_>,
) -> StructuredProviderContext {
    let mut scratch = SelectionScratch {
        work_budget: options.bounded_reconstruction.then(ReconstructionBudget::default),
        ..SelectionScratch::default()
    };
    for omission in options.initial_omissions {
        scratch.add_omission(tracer, &omission.source, omission.reason);
    }
    if let Some(summary) = options.initial_omission_summary {
        scratch.omission_summary.merge(&summary);
    }

    let file_limit = options.context_limits.get(Name::ProjectInstructionFileBytes);
    let total_limit = options.context_limits.get(Name::ProjectInstructionsTotalBytes);
    let workspace_root = path_text(options.workspace_root);

    let mut global_rule: Option<LoadedRule> = None;
    let mut global_source: Option<String> = None;
    let mut resolved_home: Option<String> = None;
    let mut project_rule: Option<LoadedRule> = None;

    if options.initial {
        scratch.add_evaluated(&workspace_root);
        scratch.add_ranking_endpoint(&workspace_root);

        if let Some(profile) = options.profile {
            let source = path_text(&profile.root().join(RULE_FILE_NAME));
            global_rule =
                load_rule_for_selection(files, tracer, &mut scratch, &source, file_limit, Some(profile.root())).await;
            global_source = Some(source);
        }

        if let Some(home) = options.home {
            match files.canonicalize(Path::new(home)).await {
                Ok(home_root) => {
                    let home_root = path_text(&home_root);
                    resolved_home = Some(home_root.clone());
                    let source = path_text(&Path::new(&home_root).join(".trogonai-agent").join(RULE_FILE_NAME));
                    if options.profile.is_none() {
                        global_rule = load_rule_for_selection(
                            files,
                            tracer,
                            &mut scratch,
                            &source,
                            file_limit,
                            Some(Path::new(&home_root)),
                        )
                        .await;
                        global_source = Some(source);
                    }
                    if path_inside(Path::new(&home_root), options.workspace_root) {
                        collect_launch_ancestor_candidates(
                            &mut scratch,
                            tracer,
                            &home_root,
                            &workspace_root,
                            options.delivered_sources,
                        );
                    } else {
                        scratch.add_omission(tracer, &workspace_root, OmissionReason::HomeOutsideWorkspace);
                    }
                }
                Err(_) => scratch.add_omission(tracer, home, OmissionReason::HomeUnavailable),
            }
        } else {
            scratch.add_omission(tracer, "HOME", OmissionReason::HomeUnavailable);
        }

        if options.workspace_root.is_absolute() {
            let project_source = rule_path(&workspace_root);
            if global_source.as_deref() != Some(project_source.as_str()) {
                project_rule =
                    load_rule_for_selection(files, tracer, &mut scratch, &project_source, file_limit, None).await;
            }
        } else {
            scratch.add_omission(tracer, &workspace_root, OmissionReason::UnsafeTarget);
        }
    }

    for target in options.targets {
        collect_target_candidates(&mut scratch, tracer, options, &workspace_root, target);
    }

    let mut usable_indices = Vec::new();
    for index in 0..scratch.candidates.len() {
        let source = scratch.candidates[index].source.clone();
        match load_rule_with_budget(files, &source, file_limit, scratch.work_budget.as_mut(), None).await {
            RuleLoad::Body(body) => {
                let distance = minimum_distance(&scratch.candidates[index].scope, &scratch.ranking_endpoints);
                let candidate = &mut scratch.candidates[index];
                candidate.body = Some(body.text);
                candidate.observed_bytes = body.observed_bytes;
                candidate.distance = distance;
                usable_indices.push(index);
            }
            RuleLoad::Missing | RuleLoad::Blank => {}
            RuleLoad::Omitted(reason) => scratch.add_omission(tracer, &source, reason),
        }
    }

    let candidates = std::mem::take(&mut scratch.candidates);
    let mut usable: Vec<&RuleCandidate> = usable_indices.into_iter().map(|index| &candidates[index]).collect();
    usable.sort_by(|lhs, rhs| rank_candidate_order(lhs, rhs));
    let selected_count = usable.len().min(ProviderLimits::SCOPED_RULES);
    for (index, candidate) in usable.iter().enumerate() {
        if index < selected_count {
            scratch.add_delivered(&candidate.source);
        } else {
            scratch.add_omission(tracer, &candidate.source, OmissionReason::SelectionCap);
        }
    }
    let selected = &mut usable[..selected_count];
    selected.sort_by(|lhs, rhs| render_candidate_order(lhs, rhs));

    let mut out = String::new();
    let mut rendered_rules: Vec<RenderedRule> = Vec::new();

    if global_rule.is_some() || project_rule.is_some() || !selected.is_empty() {
        append_section(&mut out, "project-instructions-guidance", PROJECT_INSTRUCTION_GUIDANCE);
    }
    if let Some(rule) = &global_rule {
        let start = out.len();
        append_section_from(&mut out, "global-rules", &rule.source, &rule.body);
        let truncated = append_project_instruction_limit_marker(
            &mut out,
            &mut scratch,
            &rule.source,
            rule.observed_bytes,
            file_limit,
        );
        rendered_rules.push(RenderedRule {
            source: rule.source.clone(),
            start,
            end: out.len(),
            is_global: true,
            scope: InstructionScopeMetadata::Global,
            observed_bytes: rule.observed_bytes,
            included_bytes: rule.body.len(),
            truncated,
        });
    }
    for candidate in selected
        .iter()
        .filter(|candidate| candidate.class == CandidateClass::Ancestor)
    {
        render_scoped_candidate(&mut out, &mut scratch, &mut rendered_rules, candidate, file_limit);
    }
    if let Some(rule) = &project_rule {
        let start = out.len();
        append_section_from(&mut out, "project-rules", &rule.source, &rule.body);
        let truncated = append_project_instruction_limit_marker(
            &mut out,
            &mut scratch,
            &rule.source,
            rule.observed_bytes,
            file_limit,
        );
        rendered_rules.push(RenderedRule {
            source: rule.source.clone(),
            start,
            end: out.len(),
            is_global: false,
            scope: InstructionScopeMetadata::Workspace,
            observed_bytes: rule.observed_bytes,
            included_bytes: rule.body.len(),
            truncated,
        });
    }
    for candidate in selected
        .iter()
        .filter(|candidate| candidate.class == CandidateClass::Target)
    {
        render_scoped_candidate(&mut out, &mut scratch, &mut rendered_rules, candidate, file_limit);
    }

    scratch.omissions.sort_by(omission_order);
    let omissions = std::mem::take(&mut scratch.omissions);
    for omission in &omissions {
        append_omission(&mut out, omission);
    }
    scratch.omissions = omissions;
    if let Some(summary) = scratch.omission_summary.finish() {
        append_omission_summary(&mut out, &summary);
    }
    append_omission_summary_notice(&mut scratch, tracer);
    scratch.delivered_sources.sort();
    scratch.evaluated_endpoints.sort();

    let (content, retained_rules) = if out.is_empty() {
        (None, Vec::new())
    } else if out.len() > total_limit.effective_bytes() {
        let capped = cap_project_instructions_total(&mut scratch, &out, &rendered_rules, total_limit);
        (Some(capped.text), capped.retained_rules)
    } else {
        (Some(out), rendered_rules)
    };
    let included: Vec<IncludedInstructionMetadata> = content.as_deref().map_or_else(Vec::new, |text| {
        retained_rules
            .iter()
            .map(|rule| IncludedInstructionMetadata {
                source: rule.source.clone(),
                scope: rule.scope.clone(),
                content_revision: Sha256::digest(&text.as_bytes()[rule.start..rule.end]).into(),
                start_byte: rule.start,
                end_byte: rule.end,
                included_bytes: rule.included_bytes,
            })
            .collect()
    });
    let truncations = retained_rules
        .iter()
        // A body only trimmed of surrounding whitespace was not cut short.
        .filter(|rule| rule.truncated)
        .map(|rule| InstructionTruncationMetadata {
            source: rule.source.clone(),
            observed_bytes: rule.observed_bytes,
            included_bytes: rule.included_bytes,
        })
        .collect();

    StructuredProviderContext {
        context: ProviderContext {
            rule_reports: Vec::new(),
            unavailable_sources: Vec::new(),
            source_stamps: included
                .iter()
                .map(
                    |rule: &IncludedInstructionMetadata| trogonai_harness_types::context_note::ContextSourceStamp {
                        source: rule.source.clone(),
                        revision: trogonai_harness_types::hash::ContentHash::from_bytes(rule.content_revision),
                    },
                )
                .collect(),
            content,
            delivered_sources: retained_rules.iter().map(|rule| rule.source.clone()).collect(),
            evaluated_endpoints: scratch.evaluated_endpoints,
            notices: scratch.notices,
            delivery: None,
        },
        included,
        omissions: scratch.omissions,
        truncations,
        home_root: resolved_home,
    }
}

/// Writes one scoped rule and whatever its truncation marker says.
fn render_scoped_candidate(
    out: &mut String,
    scratch: &mut SelectionScratch,
    rendered_rules: &mut Vec<RenderedRule>,
    candidate: &RuleCandidate,
    limit: Resolved,
) {
    let body = candidate.body.as_deref().expect("a selected candidate has been read");
    let start = out.len();
    append_scoped_section_from(out, &candidate.source, &candidate.scope, body);
    let truncated =
        append_project_instruction_limit_marker(out, scratch, &candidate.source, candidate.observed_bytes, limit);
    rendered_rules.push(RenderedRule {
        source: candidate.source.clone(),
        start,
        end: out.len(),
        is_global: false,
        scope: match candidate.class {
            CandidateClass::Ancestor => {
                InstructionScopeMetadata::Ancestor(u32::try_from(candidate.distance).unwrap_or(u32::MAX))
            }
            CandidateClass::Target => InstructionScopeMetadata::Subtree(candidate.scope.clone()),
        },
        observed_bytes: candidate.observed_bytes,
        included_bytes: body.len(),
        truncated,
    });
}

/// Reads one rule file whose place in the output is already decided.
async fn load_rule_for_selection(
    files: &dyn FileSystem,
    tracer: &Tracer,
    scratch: &mut SelectionScratch,
    source: &str,
    limit: Resolved,
    additional_link_authority: Option<&Path>,
) -> Option<LoadedRule> {
    match load_rule_with_budget(
        files,
        source,
        limit,
        scratch.work_budget.as_mut(),
        additional_link_authority,
    )
    .await
    {
        RuleLoad::Body(body) => {
            scratch.add_delivered(source);
            Some(LoadedRule {
                source: source.to_owned(),
                body: body.text,
                observed_bytes: body.observed_bytes,
            })
        }
        RuleLoad::Missing | RuleLoad::Blank => None,
        RuleLoad::Omitted(reason) => {
            scratch.add_omission(tracer, source, reason);
            None
        }
    }
}

/// Collects the rule files between the workspace and home.
///
/// The walk stops at home rather than at the filesystem root, because a rule
/// file above home belongs to whoever administers the machine and not to the
/// person running trogonai.
fn collect_launch_ancestor_candidates(
    scratch: &mut SelectionScratch,
    tracer: &Tracer,
    home: &str,
    workspace_root: &str,
    prior_delivered: &[String],
) {
    let mut current = parent_scope(workspace_root);
    while let Some(scope) = current {
        if scope == home {
            break;
        }
        if !path_inside(Path::new(home), Path::new(scope)) {
            break;
        }
        if !append_rule_candidate(scratch, tracer, scope, CandidateClass::Ancestor, prior_delivered) {
            break;
        }
        current = parent_scope(scope);
    }
}

/// Collects the rule files between one thing the turn is about and the root.
fn collect_target_candidates(
    scratch: &mut SelectionScratch,
    tracer: &Tracer,
    options: &SelectionOptions<'_>,
    workspace_root: &str,
    target: &ApplicableTarget,
) {
    let raw_endpoint = match target.kind {
        TargetEntryKind::File => parent_scope(&target.path).unwrap_or(&target.path),
        TargetEntryKind::Directory => &target.path,
    };
    let endpoint = if raw_endpoint.is_empty() {
        target.path.as_str()
    } else {
        raw_endpoint
    };
    if contains_string(options.evaluated_endpoints, endpoint) || contains_string(&scratch.evaluated_endpoints, endpoint)
    {
        return;
    }

    scratch.add_evaluated(endpoint);
    if !Path::new(endpoint).is_absolute() {
        let named = if target.path.is_empty() {
            "(empty target)"
        } else {
            target.path.as_str()
        };
        scratch.add_omission(tracer, named, OmissionReason::UnsafeTarget);
        return;
    }
    if !path_inside(options.workspace_root, Path::new(endpoint)) {
        return;
    }

    scratch.add_ranking_endpoint(endpoint);
    let mut current = Some(endpoint);
    while let Some(scope) = current {
        if scope == workspace_root {
            break;
        }
        if !path_inside(options.workspace_root, Path::new(scope)) {
            break;
        }
        if !append_rule_candidate(
            scratch,
            tracer,
            scope,
            CandidateClass::Target,
            options.delivered_sources,
        ) {
            break;
        }
        current = parent_scope(scope);
    }
}

/// Records the rule file a directory would have, unless it is already known.
///
/// Returns whether the walk may continue; a reconstruction budget that is full
/// stops the walk.
fn append_rule_candidate(
    scratch: &mut SelectionScratch,
    tracer: &Tracer,
    scope: &str,
    class: CandidateClass,
    prior_delivered: &[String],
) -> bool {
    let source = rule_path(scope);
    if contains_string(prior_delivered, &source) || contains_string(&scratch.delivered_sources, &source) {
        return true;
    }
    if scratch.candidates.iter().any(|candidate| candidate.source == source) {
        return scratch.work_budget.is_none();
    }
    if let Some(budget) = &mut scratch.work_budget {
        match budget.admit_candidate(&source) {
            ReconstructionAdmission::Admitted => {}
            ReconstructionAdmission::Duplicate => return true,
            ReconstructionAdmission::Exhausted => {
                scratch.add_omission(tracer, &source, OmissionReason::SelectionCap);
                return false;
            }
        }
    }
    scratch.candidates.push(RuleCandidate {
        source,
        scope: scope.to_owned(),
        class,
        body: None,
        observed_bytes: 0,
        distance: usize::MAX,
    });
    true
}

/// Reads one rule file, or says why it will not be used.
///
/// Project rules cannot import instructions from outside their own directory.
/// The global rule may additionally use the user's canonical home authority.
async fn load_rule_with_budget(
    files: &dyn FileSystem,
    path: &str,
    limit: Resolved,
    work_budget: Option<&mut ReconstructionBudget>,
    additional_link_authority: Option<&Path>,
) -> RuleLoad {
    let path = Path::new(path);
    let link = match files.read_link(path).await {
        Ok(link) => link,
        Err(_) => return RuleLoad::Omitted(OmissionReason::Unreadable),
    };
    let reading_path = if link.is_some() {
        match contained_symlink_target(files, path, additional_link_authority).await {
            Some(target) => target,
            None => return RuleLoad::Omitted(OmissionReason::Symlink),
        }
    } else {
        path.to_path_buf()
    };

    let metadata = match files.metadata(&reading_path).await {
        Ok(metadata) => metadata,
        Err(FsError::NotFound(_) | FsError::WrongKind(_)) => return RuleLoad::Missing,
        Err(_) => return RuleLoad::Omitted(OmissionReason::Unreadable),
    };
    if !metadata.is_file {
        return RuleLoad::Omitted(if link.is_some() {
            OmissionReason::Symlink
        } else {
            OmissionReason::NonRegular
        });
    }
    let Ok(observed_bytes) = usize::try_from(metadata.len) else {
        return RuleLoad::Omitted(OmissionReason::Oversized);
    };
    if observed_bytes > EMERGENCY_CEILING_BYTES {
        return RuleLoad::Omitted(OmissionReason::Oversized);
    }
    let read_len = observed_bytes
        .min(limit.effective_bytes().saturating_add(3))
        .min(EMERGENCY_CEILING_BYTES);
    if let Some(budget) = work_budget
        && !budget.admit_reads(observed_bytes, read_len)
    {
        return RuleLoad::Omitted(OmissionReason::Oversized);
    }

    // Clipping must not bypass whole-source validation or admit newly grown bytes.
    let mut validator = Utf8Validator::default();
    let mut prefix = Vec::with_capacity(read_len);
    let mut offset = 0;
    let mut has_content = false;
    while offset < observed_bytes {
        let wanted = RULE_VALIDATION_WINDOW_BYTES.min(observed_bytes - offset);
        let Ok(bytes) = files.read_range(&reading_path, offset as u64, wanted).await else {
            return RuleLoad::Omitted(OmissionReason::Unreadable);
        };
        if bytes.len() != wanted || validator.push(&bytes).is_err() {
            return RuleLoad::Omitted(OmissionReason::Unreadable);
        }
        has_content |= bytes.iter().any(|byte| !matches!(byte, b' ' | b'\t' | b'\r' | b'\n'));
        let kept = bytes.len().min(read_len.saturating_sub(prefix.len()));
        prefix.extend_from_slice(&bytes[..kept]);
        offset += wanted;
    }
    if validator.finish().is_err()
        || !matches!(
            files.metadata(&reading_path).await,
            Ok(current) if current.is_file && current.len == metadata.len
        )
    {
        return RuleLoad::Omitted(OmissionReason::Unreadable);
    }
    if !has_content {
        return RuleLoad::Blank;
    }
    let text = match std::str::from_utf8(&prefix) {
        Ok(text) => text,
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&prefix[..error.valid_up_to()]).expect("validated prefix")
        }
        Err(_) => return RuleLoad::Omitted(OmissionReason::Unreadable),
    };
    let body = line_safe_prefix(text, limit.effective_bytes())
        .trim_matches(TRIM_CHARS)
        .to_owned();
    RuleLoad::Body(RuleBody {
        text: body,
        observed_bytes,
    })
}

async fn contained_symlink_target(
    files: &dyn FileSystem,
    path: &Path,
    additional_authority: Option<&Path>,
) -> Option<PathBuf> {
    let authority = files.canonicalize(path.parent()?).await.ok()?;
    let target = files.canonicalize(path).await.ok()?;
    (path_inside(&authority, &target) || additional_authority.is_some_and(|home| path_inside(home, &target)))
        .then_some(target)
}

/// How far the nearest thing the turn is about sits below `scope`.
fn minimum_distance(scope: &str, endpoints: &[String]) -> usize {
    let scope_depth = path_depth(scope);
    let mut minimum = usize::MAX;
    for endpoint in endpoints {
        if !path_inside(Path::new(scope), Path::new(endpoint)) {
            continue;
        }
        minimum = minimum.min(path_depth(endpoint).saturating_sub(scope_depth));
    }
    minimum
}

/// How many components a path has.
fn path_depth(path: &str) -> usize {
    let mut count = 0;
    let mut in_component = false;
    for character in path.chars() {
        if character == MAIN_SEPARATOR {
            in_component = false;
        } else if !in_component {
            count += 1;
            in_component = true;
        }
    }
    count
}

/// Which of two candidates is more likely to be wanted.
///
/// Nearest to what the turn is about first, then deepest, then by name so two
/// runs over the same project select the same rules.
fn rank_candidate_order(lhs: &RuleCandidate, rhs: &RuleCandidate) -> Ordering {
    lhs.distance
        .cmp(&rhs.distance)
        .then_with(|| path_depth(&rhs.scope).cmp(&path_depth(&lhs.scope)))
        .then_with(|| lhs.source.cmp(&rhs.source))
}

/// Which of two selected candidates the model reads first.
///
/// Shallowest first, so the model reads a project's general rules before the
/// ones that narrow them.
fn render_candidate_order(lhs: &RuleCandidate, rhs: &RuleCandidate) -> Ordering {
    path_depth(&lhs.scope)
        .cmp(&path_depth(&rhs.scope))
        .then_with(|| lhs.source.cmp(&rhs.source))
}

/// Which of two omissions is listed first.
fn omission_order(lhs: &ContextOmissionInput, rhs: &ContextOmissionInput) -> Ordering {
    lhs.source
        .cmp(&rhs.source)
        .then_with(|| lhs.reason.index().cmp(&rhs.reason.index()))
}

/// Whether `value` is already in `strings`.
fn contains_string(strings: &[String], value: &str) -> bool {
    strings.iter().any(|candidate| candidate == value)
}

/// The rule file a directory would have.
fn rule_path(scope: &str) -> String {
    path_text(&Path::new(scope).join(RULE_FILE_NAME))
}

/// A path as the text everything here compares and renders.
fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// The directory part of a path, or nothing when it has none.
fn parent_scope(path: &str) -> Option<&str> {
    let parent = Path::new(path).parent()?.to_str()?;
    (!parent.is_empty()).then_some(parent)
}

/// Writes a section the runtime itself wrote the body of.
fn append_section(out: &mut String, tag: &str, body: &str) {
    if body.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    write!(out, "<{tag}>\n{body}\n</{tag}>").expect(WRITE_INTO_STRING_CANNOT_FAIL);
}

/// Writes a section, naming the file its body came out of.
fn append_section_from(out: &mut String, tag: &str, from_path: &str, body: &str) {
    if body.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    write!(
        out,
        "<{tag} from=\"{}\">\n{}\n</{tag}>",
        ModelScalar::encode(from_path),
        ModelBody::encode(body)
    )
    .expect(WRITE_INTO_STRING_CANNOT_FAIL);
}

/// Writes a section, naming both the file and the directory it governs.
fn append_scoped_section_from(out: &mut String, from_path: &str, scope: &str, body: &str) {
    if body.is_empty() {
        return;
    }
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    write!(
        out,
        "<scoped-rules from=\"{}\" scope=\"{}\">\n{}\n</scoped-rules>",
        ModelScalar::encode(from_path),
        ModelScalar::encode(scope),
        ModelBody::encode(body)
    )
    .expect(WRITE_INTO_STRING_CANNOT_FAIL);
}

/// Tells the model one thing was left out, and why.
fn append_omission(out: &mut String, omission: &ContextOmissionInput) {
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str("<project-rules-omitted from=\"");
    let source_truncated = write_bounded_omission_source(out, &omission.source);
    out.push('"');
    if source_truncated {
        write!(
            out,
            " source_bytes=\"{}\" source_sha256=\"{}\"",
            omission.source.len(),
            omission_source_digest(&omission.source)
        )
        .expect(WRITE_INTO_STRING_CANNOT_FAIL);
    }
    write!(out, " reason=\"{}\" />", ModelScalar::encode(omission.reason.label()))
        .expect(WRITE_INTO_STRING_CANNOT_FAIL);
}

/// Tells the model how much more was left out than it was shown.
fn append_omission_summary(out: &mut String, summary: &ContextOmissionSummary) {
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    write!(
        out,
        "<project-rules-omitted-summary omitted_count=\"{}\" reasons=\"",
        summary.omitted_count
    )
    .expect(WRITE_INTO_STRING_CANNOT_FAIL);
    write_omission_reason_counts(out, &summary.reason_counts, false);
    write!(out, "\" records_sha256=\"{}\" />", short_digest(&summary.digest)).expect(WRITE_INTO_STRING_CANNOT_FAIL);
}

/// Tells the person how much more was left out, when any of it is theirs to fix.
fn append_omission_summary_notice(scratch: &mut SelectionScratch, tracer: &Tracer) {
    let Some(summary) = scratch.omission_summary.finish() else {
        return;
    };
    let digest = short_digest(&summary.digest);
    if tracer.scope_enabled(PROJECT_CONTEXT_TRACE_SCOPE) {
        tracer.write_log(
            PROJECT_CONTEXT_TRACE_SCOPE,
            format_args!(
                "project_rules_omitted_summary omitted_count={} records_sha256={digest}",
                summary.omitted_count
            ),
        );
    }

    let hidden_count = summary.reason_counts[OmissionReason::HomeOutsideWorkspace.index()];
    let actionable_count = summary.omitted_count - hidden_count;
    if actionable_count == 0 {
        return;
    }

    let mut notice = String::new();
    write!(
        notice,
        "[context] project instructions action=omitted summary: {actionable_count} additional records; reasons=\""
    )
    .expect(WRITE_INTO_STRING_CANNOT_FAIL);
    write_omission_reason_counts(&mut notice, &summary.reason_counts, true);
    write!(
        notice,
        "\" records_sha256={digest}; repair=review the listed omission reasons"
    )
    .expect(WRITE_INTO_STRING_CANNOT_FAIL);
    scratch.notices.push(notice);
}

/// Writes how many things each reason accounts for.
fn write_omission_reason_counts(out: &mut String, counts: &[usize; OmissionReason::COUNT], actionable_only: bool) {
    let mut wrote_any = false;
    for reason in OmissionReason::ALL {
        let count = counts[reason.index()];
        if count == 0 || (actionable_only && reason == OmissionReason::HomeOutsideWorkspace) {
            continue;
        }
        if wrote_any {
            out.push_str(", ");
        }
        write!(out, "{}:{count}", reason.label()).expect(WRITE_INTO_STRING_CANNOT_FAIL);
        wrote_any = true;
    }
}

/// Records one omission in the trace, bounding a source nobody bounded.
fn log_bounded_omission(tracer: &Tracer, reason: OmissionReason, source: &str) {
    if !tracer.scope_enabled(PROJECT_CONTEXT_TRACE_SCOPE) {
        return;
    }
    let mut escaped = String::new();
    if source.len() <= OMISSION_SOURCE_PREFIX_BYTES {
        write_escaped(&mut escaped, source);
        tracer.write_log(
            PROJECT_CONTEXT_TRACE_SCOPE,
            format_args!("project_rules_omitted reason={} source=\"{escaped}\"", reason.label()),
        );
        return;
    }
    write_escaped(&mut escaped, prefix_by_bytes(source, OMISSION_SOURCE_PREFIX_BYTES));
    tracer.write_log(
        PROJECT_CONTEXT_TRACE_SCOPE,
        format_args!(
            "project_rules_omitted reason={} source=\"{escaped}...\" source_bytes={} source_sha256={}",
            reason.label(),
            source.len(),
            omission_source_digest(source)
        ),
    );
}

/// Writes a source, shortened when it is long enough to be a payload itself.
///
/// Answers whether it was shortened, because a shortened source is no longer a
/// name anybody can look up and the caller has to say what the whole one hashed
/// to instead.
fn write_bounded_omission_source(out: &mut String, source: &str) -> bool {
    if source.len() <= OMISSION_SOURCE_PREFIX_BYTES {
        write!(out, "{}", ModelScalar::encode(source)).expect(WRITE_INTO_STRING_CANNOT_FAIL);
        return false;
    }
    write!(
        out,
        "{}...",
        ModelScalar::encode(prefix_by_bytes(source, OMISSION_SOURCE_PREFIX_BYTES))
    )
    .expect(WRITE_INTO_STRING_CANNOT_FAIL);
    true
}

/// What a source hashes to, shortened to what a person compares by eye.
fn omission_source_digest(source: &str) -> String {
    short_digest(&Sha256::digest(source.as_bytes()))
}

/// The first twelve bytes of a digest, in lowercase hex.
fn short_digest(digest: &[u8]) -> String {
    trogonai_harness_types::hex::encode(&digest[..digest.len().min(12)])
}

/// What a person would do about one reason.
fn write_omission_repair(out: &mut String, reason: OmissionReason) {
    match reason {
        OmissionReason::HomeUnavailable => out.push_str("set HOME to an accessible directory"),
        OmissionReason::HomeOutsideWorkspace => out.push_str("open a workspace below HOME"),
        OmissionReason::UnsafeTarget => out.push_str("use an absolute local target"),
        OmissionReason::Unreadable => out.push_str("make the rule file readable UTF-8"),
        OmissionReason::Oversized => write!(out, "keep the rule file smaller than {EMERGENCY_CEILING_BYTES} bytes")
            .expect(WRITE_INTO_STRING_CANNOT_FAIL),
        OmissionReason::NonRegular => out.push_str("replace the source with a regular file"),
        OmissionReason::Symlink => out.push_str("replace the symlink with a regular file"),
        OmissionReason::SelectionCap => out.push_str("reduce applicable AGENTS.md files"),
        OmissionReason::TotalLimit => out.push_str("shorten project instructions so they fit the total byte limit"),
    }
}

/// Says a rule file was longer than one rule file may be, and whether it was.
fn append_project_instruction_limit_marker(
    out: &mut String,
    scratch: &mut SelectionScratch,
    source: &str,
    observed_bytes: usize,
    limit: Resolved,
) -> bool {
    if observed_bytes <= limit.effective_bytes() {
        return false;
    }
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    write!(
        out,
        "<context_limit name=\"project_instruction_file_bytes\" action=\"truncated\" source_file=\"{}\" observed_bytes=\"{observed_bytes}\" effective_bytes=\"{}\" source=\"{}\" override=\"--context-limit project_instruction_file_bytes=BYTES|off\" />",
        ModelScalar::encode(source),
        limit.effective_bytes(),
        limit.source.label()
    )
    .expect(WRITE_INTO_STRING_CANNOT_FAIL);

    let mut notice = String::from("[context] project instruction file \"");
    write!(
        notice,
        "{}\" truncated: observed={observed_bytes} bytes effective={} bytes source={}; override with --context-limit project_instruction_file_bytes=BYTES|off",
        ModelScalar::encode(source),
        limit.effective_bytes(),
        limit.source.label()
    )
    .expect(WRITE_INTO_STRING_CANNOT_FAIL);
    scratch.notices.push(notice);
    true
}

/// Drops whole rules until the rendered instructions fit.
///
/// The global rule and the nearest one are tried first, because those are the
/// two a person would keep if asked: the one that is true everywhere and the one
/// that is true here.
fn cap_project_instructions_total(
    scratch: &mut SelectionScratch,
    full: &str,
    rendered_rules: &[RenderedRule],
    limit: Resolved,
) -> CappedInstructions {
    let consequence_start = rendered_rules.last().map_or(0, |rule| rule.end);
    let observed_bytes = consequence_start;
    let effective_limit = limit.effective_bytes();
    if observed_bytes <= effective_limit {
        return CappedInstructions {
            text: full.to_owned(),
            retained_rules: rendered_rules.to_vec(),
        };
    }

    let mut retained = vec![false; rendered_rules.len()];
    let preamble_end = rendered_rules.first().map_or(0, |rule| rule.start);
    let include_preamble = preamble_end > 0 && preamble_end <= effective_limit;
    let preamble_bytes = if include_preamble { preamble_end } else { 0 };
    let mut retained_bytes = 0usize;

    if preamble_end == 0 || include_preamble {
        let take = |index: usize, retained: &mut Vec<bool>, retained_bytes: &mut usize| {
            let length = rendered_rules[index].end - rendered_rules[index].start;
            if project_rule_fits_total_limit(effective_limit, preamble_bytes, *retained_bytes, length) {
                retained[index] = true;
                *retained_bytes += length;
            }
        };
        if let Some(index) = rendered_rules.iter().position(|rule| rule.is_global) {
            take(index, &mut retained, &mut retained_bytes);
        }
        if let Some(closest) = rendered_rules.len().checked_sub(1)
            && !retained[closest]
        {
            take(closest, &mut retained, &mut retained_bytes);
        }
        for index in 0..rendered_rules.len() {
            if retained[index] {
                continue;
            }
            take(index, &mut retained, &mut retained_bytes);
        }
    }

    let mut omitted_names = String::new();
    let mut omitted_count = 0usize;
    for (rule, keep) in rendered_rules.iter().zip(&retained) {
        if *keep {
            continue;
        }
        if omitted_count > 0 {
            omitted_names.push_str(", ");
        }
        write!(omitted_names, "{}", ModelScalar::encode(&rule.source)).expect(WRITE_INTO_STRING_CANNOT_FAIL);
        omitted_count += 1;
        // The marker and the notice below already tell the model and the
        // person; this keeps the record for telemetry.
        if scratch.omissions.len() < RETAINED_OMISSION_COUNT {
            scratch.omissions.push(ContextOmissionInput {
                source: rule.source.clone(),
                reason: OmissionReason::TotalLimit,
            });
        }
    }

    let mut capped = String::new();
    let mut retained_rules = Vec::new();
    if include_preamble {
        capped.push_str(&full[..preamble_end]);
    }
    for (rule, keep) in rendered_rules.iter().zip(&retained) {
        if *keep {
            let start = capped.len();
            capped.push_str(&full[rule.start..rule.end]);
            let mut retained_rule = rule.clone();
            retained_rule.start = start;
            retained_rule.end = capped.len();
            retained_rules.push(retained_rule);
        }
    }
    let prior_consequences = full[consequence_start..].trim_start_matches(['\r', '\n']);
    if !prior_consequences.is_empty() {
        if !capped.is_empty() {
            capped.push_str("\n\n");
        }
        capped.push_str(prior_consequences);
    }
    if !capped.is_empty() {
        capped.push_str("\n\n");
    }
    capped.push_str(&project_instructions_limit_marker(
        observed_bytes,
        effective_limit,
        limit.source.label(),
        omitted_count,
    ));

    scratch.notices.push(format!(
        "[context] project instructions omitted {omitted_count} source(s) ({omitted_names}): observed={observed_bytes} bytes effective={effective_limit} bytes source={}; override with --context-limit project_instructions_total_bytes=BYTES|off",
        limit.source.label()
    ));
    CappedInstructions {
        text: capped,
        retained_rules,
    }
}

/// Says how much was left out of the instructions altogether.
fn project_instructions_limit_marker(
    observed_bytes: usize,
    effective_bytes: usize,
    source: &str,
    omitted_count: usize,
) -> String {
    format!(
        "<context_limit name=\"project_instructions_total_bytes\" action=\"omitted\" omitted_count=\"{omitted_count}\" observed_bytes=\"{observed_bytes}\" effective_bytes=\"{effective_bytes}\" source=\"{source}\" override=\"--context-limit project_instructions_total_bytes=BYTES|off\" />"
    )
}

/// Whether one more rule still fits under the total limit.
const fn project_rule_fits_total_limit(
    effective_bytes: usize,
    preamble_bytes: usize,
    retained_bytes: usize,
    candidate_bytes: usize,
) -> bool {
    preamble_bytes + retained_bytes + candidate_bytes <= effective_bytes
}

#[cfg(test)]
mod tests;
