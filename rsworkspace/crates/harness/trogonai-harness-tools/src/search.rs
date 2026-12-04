//! The `semantic_search` tool.

use crate::tool_schema::{ObjectSchema, Property, shipped_name};
use std::fmt::Write as _;
use std::future::{Future, poll_fn};
use std::path::Path;
use std::pin::pin;
use std::task::Poll;

use async_trait::async_trait;

use trogonai_harness_contracts::{
    PermissionTarget, TargetEntries, TargetEntryKind, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::{CancelToken, FileReadLimit, FileSystem, FsError};
use trogonai_harness_text::ascii::contains_ignore_case;
use trogonai_harness_text::{is_model_safe, prefix_by_bytes};
use trogonai_harness_workspace::{
    DEFAULT_MAX_LIST_ENTRIES, DiscoveryCoverage, DiscoveryError, DiscoveryOptions, FileDiscovery, PathScope,
    ResolveMode, WorkspaceRoot,
};

use crate::excerpt::ReadLimits;
use crate::fs::{CandidateNotes, Fields, Refusal, access_denied_body, locate, shown, workspace};

mod constants;
use constants::{
    BASENAME_SCORE, MAX_KEYWORDS, MIN_KEYWORD_BYTES, PATH_DESCRIPTION, QUERY_DESCRIPTION, SCANNED_FILE_CAP,
    SEMANTIC_SEARCH_DESCRIPTION, STOP_WORDS, WALK_ENTRY_CAP, WRITE_CANNOT_FAIL,
};

/// Arguments to [`SemanticSearchTool`].
struct SearchArgs {
    /// What the model is looking for, in its own words.
    query: String,
    /// Where to look, defaulting to the workspace root.
    path: String,
}

impl SearchArgs {
    fn read(arguments: &serde_json::Value) -> Result<Self, ToolError> {
        let fields = Fields::of("semantic_search", arguments)?;
        Ok(Self {
            query: fields.string("query")?,
            path: fields.optional_typed_string("path")?.unwrap_or(".").to_owned(),
        })
    }
}

/// The words a query is searched by.
///
/// A value rather than a slice of slices because the split is the whole of the query
/// understanding this tool has, and scoring a line against it is the same question every caller
/// asks.
#[derive(Debug, Default)]
struct Keywords(Vec<String>);

impl Keywords {
    /// Cuts a query into the words worth looking for.
    fn of(query: &str) -> Self {
        let mut words = Vec::new();
        for word in query.split(is_splitter) {
            if words.len() == MAX_KEYWORDS {
                break;
            }
            if word.len() < MIN_KEYWORD_BYTES {
                continue;
            }
            if STOP_WORDS.iter().any(|stop| word.eq_ignore_ascii_case(stop)) {
                continue;
            }
            words.push(word.to_owned());
        }
        Self(words)
    }

    /// Whether the query said nothing to search for.
    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// How many of the words appear in one piece of text.
    ///
    /// A word is counted once however often it occurs, so a line that repeats a
    /// term does not outrank a line that answers the whole query.
    fn matches_in(&self, text: &str) -> u32 {
        u32::try_from(
            self.0
                .iter()
                .filter(|keyword| contains_ignore_case(text, keyword))
                .count(),
        )
        .unwrap_or(u32::MAX)
    }
}

fn is_splitter(character: char) -> bool {
    matches!(character, ' ' | '\t' | ',' | '.' | ';' | ':' | '?' | '!')
}

/// How well one file answered the query, and the best line to show for it.
#[derive(Debug, Default)]
struct FileScore {
    /// The file as the model could ask for it again.
    path: String,
    /// Keyword hits across the whole file, plus its name.
    score: u32,
    /// The line that held the most keywords.
    sample: String,
    /// Which line that was, counted from one, or zero when only the name matched.
    line_number: usize,
}

enum FileScoring {
    Scored(FileScore),
    Oversized,
    NonText,
}

enum FileScoringError {
    Fs(FsError),
    Cancelled,
}

#[derive(Debug, Default)]
struct OversizedFiles(usize);

impl OversizedFiles {
    fn record(&mut self) {
        self.0 = self.0.saturating_add(1);
    }

    fn append_notice(&self, out: &mut String) {
        if self.0 > 0 {
            writeln!(
                out,
                "... results may be incomplete; {} file(s) exceeded the {SCANNED_FILE_CAP}-byte search limit",
                self.0
            )
            .expect(WRITE_CANNOT_FAIL);
        }
    }
}

/// Searches workspace files for the keywords of a natural-language query.
#[derive(Debug)]
pub struct SemanticSearchTool {
    spec: ToolSpec,
}

impl Default for SemanticSearchTool {
    fn default() -> Self {
        Self::new()
    }
}

impl SemanticSearchTool {
    /// The tool as the model is offered it.
    #[must_use]
    pub fn new() -> Self {
        Self {
            spec: ToolSpec {
                name: shipped_name("semantic_search"),
                description: SEMANTIC_SEARCH_DESCRIPTION.to_owned(),
                input_schema: ObjectSchema::open(
                    vec![
                        ("query", Property::string(QUERY_DESCRIPTION)),
                        ("path", Property::string(PATH_DESCRIPTION)),
                    ],
                    vec!["query"],
                )
                .to_value(),
                risk: ToolRisk::ReadOnly,
                permission_target: PermissionTarget::PathOptionalExisting,
            },
        }
    }
}

#[async_trait(?Send)]
impl Tool for SemanticSearchTool {
    fn runs_in_parallel(&self) -> bool {
        true
    }

    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn target_entries(&self) -> TargetEntries {
        TargetEntries::Every(TargetEntryKind::Directory)
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        check_cancelled(&context.cancel)?;
        let args = SearchArgs::read(&arguments)?;
        let workspace_root = workspace(context)?;

        let resolved = locate(
            &args.path,
            ResolveMode::Existing,
            PathScope::WorkspaceOrExternal,
            &workspace_root,
            context,
        )
        .await
        .map_err(|error| root_failure(Refusal::of_resolution(&error), &args.path))?;
        let absolute = resolved.as_path().to_path_buf();
        let relative = shown(&resolved, &workspace_root);

        let metadata = context
            .host
            .files()
            .metadata(&absolute)
            .await
            .map_err(|error| root_failure(Refusal::of_host(&error), &args.path))?;
        check_cancelled(&context.cancel)?;

        let keywords = Keywords::of(&args.query);
        if keywords.is_empty() {
            return Ok(ToolOutcome::text("[search] empty query\n".to_owned()));
        }

        let mut found = Found::default();
        if metadata.is_dir {
            let scope = if workspace_root.contains(&absolute) {
                workspace_root.clone()
            } else {
                WorkspaceRoot::new(absolute.clone()).map_err(|error| ToolError::Denied(error.to_string()))?
            };
            search_directory(
                context,
                &SearchRoot {
                    absolute: &absolute,
                    relative: &relative,
                    scope: &scope,
                },
                &keywords,
                &args.path,
                &mut found,
            )
            .await?;
        } else {
            let score = score_file(context.host.files(), &absolute, &absolute, &keywords, &context.cancel)
                .await
                .map_err(|error| match error {
                    FileScoringError::Fs(error) => root_failure(Refusal::of_host(&error), &args.path),
                    FileScoringError::Cancelled => ToolError::Cancelled,
                })?;
            found.keep(relative, score);
        }

        check_cancelled(&context.cancel)?;

        found
            .results
            .sort_by(|left, right| right.score.cmp(&left.score).then_with(|| left.path.cmp(&right.path)));

        Ok(ToolOutcome::text(found.render(&args.query)))
    }
}

/// Where a search starts and what it may not leave.
struct SearchRoot<'a> {
    /// The directory being walked.
    absolute: &'a Path,
    /// That directory as the model could name it.
    relative: &'a str,
    /// The root a symlink target has to stay under to be read.
    scope: &'a WorkspaceRoot,
}

/// What a search has collected so far.
///
/// The two flags are what the closing notes are written from, and they travel with the results
/// because a caller that reads the results without them is reading a list that says nothing
/// about what it left out.
#[derive(Debug, Default)]
struct Found {
    /// Every file that scored, ranked once the walk is done.
    results: Vec<FileScore>,
    /// Whether the walk stopped before it ran out of files.
    discovery_coverage: DiscoveryCoverage,
    skipped_overlong: usize,
    /// Whether scoring stopped before it ran out of matches.
    result_capped: bool,
    read_failures: usize,
    oversized_files: OversizedFiles,
}

impl Found {
    /// Records a file that scored, or reports that there is no room left.
    fn keep(&mut self, path: String, scoring: FileScoring) -> bool {
        let score = match scoring {
            FileScoring::Scored(score) => score,
            FileScoring::Oversized => {
                self.oversized_files.record();
                return true;
            }
            FileScoring::NonText => return true,
        };
        if score.score == 0 {
            return true;
        }
        if self.results.len() >= retained_result_cap() {
            self.result_capped = true;
            return false;
        }
        self.results.push(FileScore { path, ..score });
        true
    }

    fn render(&self, query: &str) -> String {
        let mut out = String::new();
        let shown = self.results.len().min(DEFAULT_MAX_LIST_ENTRIES);

        CandidateNotes {
            coverage: self.discovery_coverage,
            candidate_cap: WALK_ENTRY_CAP,
            skipped_overlong: self.skipped_overlong,
        }
        .write(&mut out);
        if self.read_failures > 0 {
            // Coverage must survive the downstream clamp even when hits fill it.
            writeln!(
                out,
                "... results may be incomplete; {} file(s) could not be read",
                self.read_failures
            )
            .expect(WRITE_CANNOT_FAIL);
        }
        self.oversized_files.append_notice(&mut out);

        if shown == 0 {
            writeln!(out, "[search] no results for: {query}").expect(WRITE_CANNOT_FAIL);
        } else {
            writeln!(out, "[search] {shown} results for: {query}").expect(WRITE_CANNOT_FAIL);
            for entry in &self.results[..shown] {
                let clipped = prefix_by_bytes(&entry.sample, ReadLimits::DEFAULT.max_line_length);
                writeln!(out, "{}:{}: {clipped}", entry.path, entry.line_number).expect(WRITE_CANNOT_FAIL);
            }
            if self.results.len() > shown {
                writeln!(out, "... and {} more", self.results.len() - shown).expect(WRITE_CANNOT_FAIL);
            }
        }

        if self.result_capped {
            out.push_str("... results may be incomplete; result cap reached before all matching files were scored\n");
        }
        out
    }
}

/// How many scoring files are held before the walk stops looking for more.
///
/// Twice what is shown, so that the "and N more" line is honest about there being more without
/// the walk paying for a full ranking of a tree where everything matches.
fn retained_result_cap() -> usize {
    DEFAULT_MAX_LIST_ENTRIES.saturating_mul(2).max(1)
}

async fn search_directory(
    context: &ToolContext,
    root: &SearchRoot<'_>,
    keywords: &Keywords,
    requested: &str,
    found: &mut Found,
) -> Result<(), ToolError> {
    let walk = WorkspaceRoot::new(root.absolute).map_err(|error| ToolError::Denied(error.to_string()))?;
    let options = DiscoveryOptions::new()
        .without_ignore_rules()
        .including_hidden()
        .sorted()
        .with_candidate_cap(WALK_ENTRY_CAP);

    let discovered = FileDiscovery::new(context.host.file_system())
        .files(&walk, &options, &context.cancel)
        .await
        .map_err(|error| discovery_failure(&error, requested))?;

    found.discovery_coverage = discovered.coverage;
    found.skipped_overlong = discovered.skipped_overlong;

    for entry in &discovered.paths {
        check_cancelled(&context.cancel)?;
        let absolute = root.absolute.join(entry.as_str());
        let read_from = readable_target(context.host.files(), &absolute, root.scope).await;
        check_cancelled(&context.cancel)?;
        let Some(read_from) = read_from else {
            continue;
        };
        let score = match score_file(context.host.files(), &absolute, &read_from, keywords, &context.cancel).await {
            Ok(score) => score,
            Err(FileScoringError::Fs(_)) => {
                found.read_failures += 1;
                continue;
            }
            Err(FileScoringError::Cancelled) => return Err(ToolError::Cancelled),
        };
        if !found.keep(joined_display_path(root.relative, entry.as_str()), score) {
            break;
        }
    }
    Ok(())
}

fn joined_display_path(root_relative: &str, child: &str) -> String {
    if root_relative.is_empty() || root_relative == "." {
        return child.to_owned();
    }
    format!("{root_relative}/{child}")
}

/// Where an entry's bytes are actually read from, when reading it is allowed.
///
/// A symlink is the one entry a walk finds inside the root whose contents live outside it, so
/// it is the one entry whose target has to be resolved and checked before it is read.
async fn readable_target(files: &dyn FileSystem, absolute: &Path, scope: &WorkspaceRoot) -> Option<std::path::PathBuf> {
    let resolved = files.canonicalize(absolute).await.ok()?;
    let is_link = matches!(files.read_link(absolute).await, Ok(Some(_)));
    if is_link && !scope.contains(&resolved) {
        return None;
    }
    Some(resolved)
}

/// Size omissions remain distinct from completed scoring so coverage can be
/// disclosed without ranking a partial file beside files that were read whole.
async fn score_file(
    files: &dyn FileSystem,
    display: &Path,
    read_from: &Path,
    keywords: &Keywords,
    cancel: &CancelToken,
) -> Result<FileScoring, FileScoringError> {
    if cancel.is_cancelled() {
        return Err(FileScoringError::Cancelled);
    }
    let mut read = pin!(files.read_prefix_bounded(read_from, FileReadLimit::new(SCANNED_FILE_CAP + 1)));
    let mut cancelled = pin!(cancel.cancelled());
    let acquired = poll_fn(|context| {
        if cancelled.as_mut().poll(context).is_ready() {
            return Poll::Ready(Err(FileScoringError::Cancelled));
        }
        read.as_mut()
            .poll(context)
            .map(|result| result.map_err(FileScoringError::Fs))
    })
    .await;
    if cancel.is_cancelled() {
        return Err(FileScoringError::Cancelled);
    }
    let bytes = acquired?;
    if bytes.len() > SCANNED_FILE_CAP {
        return Ok(FileScoring::Oversized);
    }
    if !is_model_safe(&bytes) {
        return Ok(FileScoring::NonText);
    }
    let Ok(content) = std::str::from_utf8(&bytes) else {
        return Ok(FileScoring::NonText);
    };

    let mut score = FileScore::default();
    let mut best_line_score = 0;
    for (index, line) in content.split('\n').enumerate() {
        let line_score = keywords.matches_in(line);
        if line_score == 0 {
            continue;
        }
        score.score = score.score.saturating_add(line_score);
        if line_score > best_line_score {
            best_line_score = line_score;
            score.sample = line.to_owned();
            score.line_number = index + 1;
        }
    }

    let basename = display
        .file_name()
        .map_or(String::new(), |name| name.to_string_lossy().into_owned());
    score.score = score
        .score
        .saturating_add(keywords.matches_in(&basename).saturating_mul(BASENAME_SCORE));
    Ok(FileScoring::Scored(score))
}

fn check_cancelled(cancel: &CancelToken) -> Result<(), ToolError> {
    if cancel.is_cancelled() {
        return Err(ToolError::Cancelled);
    }
    Ok(())
}

fn root_failure(refusal: Refusal, requested: &str) -> ToolError {
    match refusal {
        Refusal::AccessDenied(error) => access_denied_body("semantic_search", requested, error),
        Refusal::Failed(error) => ToolError::Failed(format!("semantic_search failed: {error}")),
    }
}

fn discovery_failure(error: &DiscoveryError, requested: &str) -> ToolError {
    let refusal = match error {
        DiscoveryError::Fs(failure) => Refusal::of_host(failure),
        DiscoveryError::Cancelled => Refusal::Failed("Cancelled"),
        DiscoveryError::ResourceLimit(limit) => {
            return ToolError::Failed(format!("semantic_search failed: {limit}"));
        }
        DiscoveryError::Incomplete(coverage) => {
            let mut body = "semantic_search failed: incomplete discovery\n".to_owned();
            CandidateNotes {
                coverage: *coverage,
                ..CandidateNotes::none()
            }
            .write(&mut body);
            return ToolError::Failed(body);
        }
    };
    root_failure(refusal, requested)
}
