wit_bindgen::generate!({
    path: "../../../wit",
    world: "trogonstack:trogonai-tool/search-tool",
    generate_all,
});

use exports::trogonstack::trogonai_tool::tool::Guest;
use trogonstack::trogonai_invocation::invocation_context::{Invocation, ToolAuthority};
pub(super) use trogonstack::trogonai_tool::types::CallError;
use trogonstack::trogonai_tool::types::{
    ActivityKind, ApprovalPolicy, CallRequest, Definition, HostEffect, HostExecutionPolicy, HostReplayPolicy,
    LabelArgKind, Outcome, PageRequest, PermissionTarget, Presentation, Risk, WorkspaceError, WorkspacePath,
};
use trogonstack::trogonai_tool::workspace_search::{self, GrepOptions, Query, SearchRequest, SearchTarget};
pub(super) use workspace_search::OutputMode;
#[cfg(not(feature = "glob"))]
pub(super) use workspace_search::{Match, MatchCounts};

use super::{Value, render, shown_under, string_field};
use crate::constants::{
    ACTION_LABEL, CANDIDATES, COMPLETED_ACTION_LABEL, DEFAULT_ENTRIES, DESCRIPTION, FOOTER_RESERVE_BYTES, NAME, SCHEMA,
};
#[cfg(not(feature = "glob"))]
use crate::constants::{MAX_CONTEXT_LINES, MAX_ENTRIES};

pub struct Component;

impl Guest for Component {
    fn describe() -> Definition {
        Definition {
            name: NAME.to_owned(),
            description: DESCRIPTION.to_owned(),
            input_schema_json: SCHEMA.to_owned(),
            risk: Risk::ReadOnly,
            approval_policy: ApprovalPolicy::Standard,
            permission_target: PermissionTarget::PathOptionalExisting,
            requires_approval: true,
            available: true,
            provider_executed: false,
            runs_in_parallel: false,
            execution_policy: Some(HostExecutionPolicy {
                effect: HostEffect::ReadOnly,
                // Each call gets a store of its own, walks the workspace on a
                // blocking thread of its own and only reads, so calls cannot
                // see each other. Declaring no concurrency lets the host run a
                // step's searches side by side at its default read-group
                // capacity: over a real repository (#2558), 8 greps in one
                // group finished 5x sooner and 8 globs 7x sooner for about the
                // same CPU. The host also admits only as many searches at once
                // as the process's open-file limit has room for (#2561).
                concurrency: None,
                // Searching again changes nothing, so a recovered session
                // may repeat a search it cannot account for.
                replay: HostReplayPolicy::Idempotent,
            }),
            advertised: false,
            guidance: None,
            presentation: Presentation {
                activity: ActivityKind::Read,
                action_label: ACTION_LABEL.to_owned(),
                completed_action_label: COMPLETED_ACTION_LABEL.to_owned(),
                label_arg_kind: if CANDIDATES {
                    LabelArgKind::Path
                } else {
                    LabelArgKind::Pattern
                },
                label_arg_default: "files".to_owned(),
            },
            file_mutation: None,
        }
    }

    async fn call(context: Invocation, authority: ToolAuthority, request: CallRequest) -> Result<Outcome, CallError> {
        if !authority.valid() {
            return Err(CallError::Denied("tool authority was already consumed".to_owned()));
        }
        if authority.tool().value != NAME || request.name != NAME {
            return Err(CallError::Unsupported(format!(
                "this component only implements `{NAME}`"
            )));
        }
        if context.cancelled() {
            return Err(CallError::Cancelled);
        }

        if CANDIDATES && request.input_json.len() > crate::constants::MAX_CANDIDATE_INPUT_BYTES {
            return Err(CallError::InvalidArguments(
                "candidate request exceeds 64 KiB".to_owned(),
            ));
        }
        let input: Value = serde_json::from_str(&request.input_json)
            .map_err(|error| CallError::InvalidArguments(error.to_string()))?;
        let cursor = cursor(&input)?;
        let (query, pattern, grep_options) = if CANDIDATES {
            validate_candidates(&input)?;
            (Query::Candidates, None, None)
        } else {
            let pattern = string_field(&input, "pattern")?
                .filter(|pattern| !pattern.is_empty())
                .ok_or_else(|| CallError::InvalidArguments("missing pattern".to_owned()))?;
            let options = grep_options(&input, cursor.is_some())?;
            (query(&input, pattern.clone())?, Some(pattern), options)
        };
        let path = search_path(&input)?;
        let max_entries = max_entries(&input)?;
        let glob_filter = if cfg!(feature = "glob") {
            None
        } else {
            string_field(&input, "include")?
        };

        // An approved root outside the workspace is searched through the
        // id the host lent for it; the path argument names it only as
        // the permission layer already resolved it.
        let target = workspace_search::target();
        let root = match &target {
            Some(SearchTarget { root, .. }) => root.clone(),
            None => WorkspacePath {
                workspace_id: context
                    .info()
                    .workspaces
                    .first()
                    .map(|workspace| workspace.value.clone())
                    .ok_or_else(|| CallError::Failed("no workspace was admitted".to_owned()))?,
                relative_path: path.clone().unwrap_or_default(),
            },
        };
        let limit = context.info().limits.max_result_bytes;
        let budget = limit
            .checked_sub(FOOTER_RESERVE_BYTES)
            .filter(|b| *b > 0)
            .ok_or_else(|| CallError::Failed(format!("result limit of {limit} bytes is too small")))?;

        let fallback = literal_fallback(&input, &query);
        let request = |query| SearchRequest {
            root: root.clone(),
            query,
            glob_filter: glob_filter.clone(),
            max_result_bytes: u32::try_from(budget).unwrap_or(u32::MAX),
            page: PageRequest {
                cursor: cursor.clone(),
                max_entries,
            },
            grep_options,
        };
        let mut page = workspace_search::search(request(query)).await;
        if let (Err(WorkspaceError::Unsupported), Some(literal)) = (&page, fallback) {
            page = workspace_search::search(request(literal)).await;
        }
        let mut page = match page {
            Ok(page) => page,
            // The operating system refused a read the policy allowed: the
            // model is told so in the native words, and the call is not
            // recorded as a permission denial it could argue with.
            Err(WorkspaceError::PermissionDenied) => {
                let requested = match &target {
                    Some(target) => target.shown.clone(),
                    None => path.unwrap_or_else(|| ".".to_owned()),
                };
                return Ok(access_denied(&requested));
            }
            Err(error) => return Err(map_workspace_error(error)),
        };
        if context.cancelled() {
            return Err(CallError::Cancelled);
        }
        if let Some(target) = &target {
            for found in &mut page.matches {
                if found.path.workspace_id == target.root.workspace_id {
                    found.path.relative_path =
                        shown_under(&target.shown, &target.root.relative_path, &found.path.relative_path);
                }
            }
        }

        Ok(Outcome {
            content: match pattern {
                Some(pattern) => render(&page, &pattern, grep_options.map(|options| options.mode)),
                None => candidate_page(&page, limit)?,
            },
            images: Vec::new(),
            is_error: false,
            touched_paths: Vec::new(),
            coverage: None,
            read: None,
            observations: None,
        })
    }
}

fn validate_candidates(input: &Value) -> Result<(), CallError> {
    let fields = input
        .as_object()
        .ok_or_else(|| CallError::InvalidArguments("expected an object".to_owned()))?;
    for (name, value) in fields {
        let valid = match name.as_str() {
            "path" | "include" | "cursor" => value.as_str().is_some_and(|text| !text.is_empty()),
            "head_limit" => value
                .as_u64()
                .is_some_and(|limit| (1..=u64::from(DEFAULT_ENTRIES)).contains(&limit)),
            _ => false,
        };
        if !valid {
            return Err(CallError::InvalidArguments("invalid candidate search field".to_owned()));
        }
    }
    Ok(())
}

fn candidate_page(page: &Page, limit: u64) -> Result<String, CallError> {
    let paths = Value::from_iter(page.matches.iter().map(|hit| hit.path.relative_path.as_str()));
    let content = Value::from_iter([
        ("paths", paths),
        ("cursor", page.next.as_deref().into()),
        ("incomplete", page.incomplete.into()),
        ("truncated", page.truncated.into()),
    ])
    .to_string();
    // Quoting paths and expanding an admitted root can outgrow the host's raw page.
    if content.len() as u64 > limit {
        return Err(CallError::Failed(
            "candidate page exceeds the result limit; reduce head_limit".to_owned(),
        ));
    }
    Ok(content)
}

#[cfg(not(feature = "glob"))]
fn search_path(input: &Value) -> Result<Option<String>, CallError> {
    let path = string_field(input, "path")?;
    if path.as_deref() == Some("") {
        return Err(CallError::InvalidArguments("path must not be empty".to_owned()));
    }
    Ok(path)
}

/// As natively, an empty path is the current directory.
#[cfg(feature = "glob")]
fn search_path(input: &Value) -> Result<Option<String>, CallError> {
    Ok(string_field(input, "path")?.filter(|path| !path.is_empty()))
}

#[cfg(not(feature = "glob"))]
fn cursor(input: &Value) -> Result<Option<String>, CallError> {
    string_field(input, "cursor")
}

/// The native glob takes no cursor: a listing longer than one page says
/// it was truncated, and the pattern or path is narrowed instead.
#[cfg(feature = "glob")]
fn cursor(_input: &Value) -> Result<Option<String>, CallError> {
    Ok(None)
}

#[cfg(not(feature = "glob"))]
fn max_entries(input: &Value) -> Result<u32, CallError> {
    match input.get("head_limit") {
        None | Some(Value::Null) => Ok(DEFAULT_ENTRIES),
        Some(value) => value
            .as_u64()
            .filter(|limit| *limit > 0)
            .map(|limit| u32::try_from(limit).unwrap_or(u32::MAX).min(MAX_ENTRIES))
            .ok_or_else(|| CallError::InvalidArguments("head_limit must be a positive integer".to_owned())),
    }
}

#[cfg(feature = "glob")]
fn max_entries(_input: &Value) -> Result<u32, CallError> {
    Ok(DEFAULT_ENTRIES)
}

#[cfg(not(feature = "glob"))]
fn query(input: &Value, pattern: String) -> Result<Query, CallError> {
    use workspace_search::{CaseSensitivity, PatternSyntax, TextPattern};

    let flag = |name: &str, unset: bool| match input.get(name) {
        None | Some(Value::Null) => Ok(unset),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(CallError::InvalidArguments(format!("{name} must be a boolean"))),
    };
    // As in rg, a pattern is a regular expression unless the call says
    // otherwise: models write `a|b` and `^def x` expecting one.
    Ok(Query::Grep(TextPattern {
        text: pattern,
        syntax: if flag("regex", true)? {
            PatternSyntax::RegularExpression
        } else {
            PatternSyntax::Literal
        },
        case: if flag("case_insensitive", false)? {
            CaseSensitivity::Insensitive
        } else {
            CaseSensitivity::Sensitive
        },
    }))
}

#[cfg(not(feature = "glob"))]
fn grep_options(input: &Value, has_cursor: bool) -> Result<Option<GrepOptions>, CallError> {
    let mode = match string_field(input, "mode")?.as_deref() {
        None | Some("matches") => OutputMode::Matches,
        Some("files_with_matches") => OutputMode::FilesWithMatches,
        Some("count") => OutputMode::Count,
        Some(_) => {
            return Err(CallError::InvalidArguments(
                "grep_files field \"mode\" must be one of matches, files_with_matches, count".to_owned(),
            ));
        }
    };
    let integer = |name: &str| match input.get(name) {
        None | Some(Value::Null) => Ok(0),
        Some(value) => value.as_u64().ok_or_else(|| {
            CallError::InvalidArguments(format!("grep_files field \"{name}\" must be a non-negative integer"))
        }),
    };
    let offset = u32::try_from(integer("offset")?).unwrap_or(u32::MAX);
    if has_cursor && offset > 0 {
        return Err(CallError::InvalidArguments(
            "offset cannot be combined with cursor; a cursor already marks where to continue".to_owned(),
        ));
    }
    let context_lines = u32::try_from(integer("context_lines")?.min(MAX_CONTEXT_LINES)).unwrap_or_default();
    Ok(Some(GrepOptions {
        mode,
        context_lines,
        offset,
    }))
}

/// A glob reads `mode` alone; the native tool's words refuse any other.
#[cfg(feature = "glob")]
fn grep_options(input: &Value, _has_cursor: bool) -> Result<Option<GrepOptions>, CallError> {
    let mode = match string_field(input, "mode")?.as_deref() {
        None | Some("matches") => OutputMode::Matches,
        Some("count") => OutputMode::Count,
        Some(_) => {
            return Err(CallError::InvalidArguments(
                "glob_files field \"mode\" must be one of matches, count".to_owned(),
            ));
        }
    };
    Ok(Some(GrepOptions {
        mode,
        context_lines: 0,
        offset: 0,
    }))
}

#[cfg(feature = "glob")]
fn query(_input: &Value, pattern: String) -> Result<Query, CallError> {
    Ok(Query::Glob(pattern))
}

/// The literal search to run when a pattern the call did not mark as a
/// regular expression does not compile as one, such as `foo(`: it means the
/// text it spells. A call that set `regex` gets the refusal instead.
#[cfg(not(feature = "glob"))]
fn literal_fallback(input: &Value, query: &Query) -> Option<Query> {
    use workspace_search::PatternSyntax;

    match query {
        Query::Grep(pattern) if matches!(input.get("regex"), None | Some(Value::Null)) => {
            Some(Query::Grep(workspace_search::TextPattern {
                syntax: PatternSyntax::Literal,
                ..pattern.clone()
            }))
        }
        _ => None,
    }
}

#[cfg(feature = "glob")]
fn literal_fallback(_input: &Value, _query: &Query) -> Option<Query> {
    None
}

/// The native body for a search root the operating system would not let
/// the host read.
fn access_denied(path: &str) -> Outcome {
    let name = const { trogonai_harness_types::ToolName::from_static(NAME) };
    Outcome {
        content: trogonai_harness_contracts::ExecutionFailure::access_denied(
            name,
            std::path::Path::new(path),
            "AccessDenied",
        )
        .to_json(),
        images: Vec::new(),
        is_error: true,
        touched_paths: Vec::new(),
        coverage: None,
        read: None,
        observations: None,
    }
}

fn map_workspace_error(error: WorkspaceError) -> CallError {
    match error {
        WorkspaceError::NotFound => CallError::Failed("search path was not found".to_owned()),
        WorkspaceError::PermissionDenied | WorkspaceError::EscapedRoot => {
            CallError::Denied("path is outside the admitted workspace".to_owned())
        }
        WorkspaceError::WrongKind => CallError::Failed("search path is not a directory this search can use".to_owned()),
        WorkspaceError::InvalidCursor => CallError::InvalidArguments(
            "cursor does not belong to this search; repeat the search without it".to_owned(),
        ),
        WorkspaceError::LimitExceeded => {
            CallError::Failed("search exceeds a host ceiling; narrow the path, pattern, or include".to_owned())
        }
        WorkspaceError::Unsupported => CallError::InvalidArguments("this pattern is not supported".to_owned()),
        WorkspaceError::Cancelled => CallError::Cancelled,
        other => CallError::Failed(format!("workspace search failed: {other:?}")),
    }
}

pub(super) type Page = workspace_search::SearchPage;

#[cfg(feature = "glob")]
pub(super) fn line(found: &workspace_search::Match) -> String {
    let path = &found.path.relative_path;
    match (found.line, &found.excerpt) {
        (Some(line), Some(excerpt)) => format!("{path}:{line}: {excerpt}"),
        (Some(line), None) => format!("{path}:{line}"),
        (None, _) => path.clone(),
    }
}

export!(Component);
