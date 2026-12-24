//! The component export, over the host imports.

use std::collections::BTreeMap;
use std::pin::pin;

use futures_util::future::{Either, select};
use trogonai_harness_types::contract::{Baseline, PathChangeKind};
use trogonai_harness_types::{ContentHash, ContentHasher};

use crate::constants::{MAX_DEPTH, MAX_DIRECTORY_ENTRIES, MAX_PROTECTED_FILES, READ_CHUNK, SYMLINK_MARKER};
use crate::glob;
use crate::output::CheckOutput;

#[allow(unsafe_code, reason = "wit-bindgen generates the export and import glue")]
mod bindings;

use bindings::exports::trogonstack::trogonai_contract::checker::Guest;
use bindings::trogonstack::trogonai_contract::types as wit;
use bindings::trogonstack::trogonai_tool::execution_values as exec;
use bindings::trogonstack::trogonai_tool::process;
use bindings::trogonstack::trogonai_tool::types as tool;
use bindings::trogonstack::trogonai_tool::workspace_read as read;
use bindings::wasi::clocks::monotonic_clock;

struct Component;

impl Guest for Component {
    async fn take_baseline(
        workspace: wit::Workspace,
        contract: wit::Contract,
    ) -> Result<wit::Baseline, wit::CheckerError> {
        let files = digest_protected(&workspace, &contract.protected).await?;
        Ok(wit::Baseline {
            files: files
                .into_iter()
                .map(|(path, hash)| wit::ProtectedFile {
                    path,
                    sha256: hash.to_string(),
                })
                .collect(),
        })
    }

    async fn evaluate(
        workspace: wit::Workspace,
        contract: wit::Contract,
        baseline: wit::Baseline,
    ) -> Result<wit::Verdict, wit::CheckerError> {
        let before = baseline_from(&baseline)?;
        let now = Baseline::new(digest_protected(&workspace, &contract.protected).await?);
        let changes = before.changes_in(&now);
        if !changes.is_empty() {
            return Ok(wit::Verdict::Tampered(
                changes
                    .into_iter()
                    .map(|change| wit::PathChange {
                        path: change.path().to_owned(),
                        kind: match change.kind() {
                            PathChangeKind::Added => wit::PathChangeKind::Added,
                            PathChangeKind::Modified => wit::PathChangeKind::Modified,
                            PathChangeKind::Removed => wit::PathChangeKind::Removed,
                        },
                    })
                    .collect(),
            ));
        }
        let mut reports = Vec::with_capacity(contract.checks.len());
        for check in contract.checks {
            let outcome = run_check(&workspace, &check).await;
            reports.push(wit::CheckReport { id: check.id, outcome });
        }
        if reports
            .iter()
            .all(|report| matches!(report.outcome, wit::CheckOutcome::Passed))
        {
            Ok(wit::Verdict::Met(reports.into_iter().map(|report| report.id).collect()))
        } else {
            Ok(wit::Verdict::Unmet(reports))
        }
    }
}

fn baseline_from(baseline: &wit::Baseline) -> Result<Baseline, wit::CheckerError> {
    let files = baseline
        .files
        .iter()
        .map(|file| {
            ContentHash::parse(&file.sha256)
                .map(|hash| (file.path.clone(), hash))
                .ok_or_else(|| {
                    wit::CheckerError::Failed(format!("the baseline digest for `{}` is not a SHA-256", file.path))
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Baseline::new(files))
}

fn at(workspace: &wit::Workspace, relative: &str) -> tool::WorkspacePath {
    tool::WorkspacePath {
        workspace_id: workspace.id.clone(),
        relative_path: relative.to_owned(),
    }
}

fn unreadable(path: &str, error: tool::WorkspaceError) -> wit::CheckerError {
    wit::CheckerError::Unreadable(wit::UnreadableFile {
        path: path.to_owned(),
        reason: format!("{error:?}"),
    })
}

/// Every file the patterns protect, with its digest, in path order.
async fn digest_protected(
    workspace: &wit::Workspace,
    patterns: &[String],
) -> Result<BTreeMap<String, ContentHash>, wit::CheckerError> {
    let mut files = BTreeMap::new();
    for pattern in patterns {
        if glob::is_literal(pattern) {
            let path = glob::literal_prefix(pattern).join("/");
            match read::stat(at(workspace, &path)).await {
                Ok(metadata) => {
                    let hash = digest_entry(workspace, &path, metadata.kind).await?;
                    if let Some(hash) = hash {
                        files.insert(path, hash);
                    }
                }
                // A protected file that does not exist yet is protected from
                // being created: the baseline simply does not list it.
                Err(tool::WorkspaceError::NotFound) => {}
                Err(error) => return Err(unreadable(&path, error)),
            }
            continue;
        }
        let start = glob::literal_prefix(pattern).join("/");
        walk(workspace, pattern, start, 0, &mut files).await?;
    }
    Ok(files)
}

/// Digests what matches `pattern` under `directory`, one level at a time.
///
/// Boxed because it recurses; each level is its own `entries` call, so the
/// host never hands over more than one directory's names at once.
fn walk<'a>(
    workspace: &'a wit::Workspace,
    pattern: &'a str,
    directory: String,
    depth: usize,
    files: &'a mut BTreeMap<String, ContentHash>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), wit::CheckerError>> + 'a>> {
    Box::pin(async move {
        if depth > MAX_DEPTH {
            return Err(wit::CheckerError::Failed(format!(
                "`{directory}` is nested deeper than a protected tree may be"
            )));
        }
        let listed = match read::entries(at(workspace, &directory), MAX_DIRECTORY_ENTRIES).await {
            Ok(listed) => listed,
            Err(tool::WorkspaceError::NotFound) if depth == 0 => return Ok(()),
            Err(error) => return Err(unreadable(&directory, error)),
        };
        if listed.truncated {
            return Err(wit::CheckerError::Failed(format!(
                "`{directory}` holds more entries than a protected directory may"
            )));
        }
        let mut entries = listed.entries;
        entries.sort_by(|left, right| left.name.cmp(&right.name));
        for entry in entries {
            let child = if directory.is_empty() {
                entry.name.clone()
            } else {
                format!("{directory}/{}", entry.name)
            };
            if entry.kind == read::EntryKind::Directory {
                walk(workspace, pattern, child, depth + 1, files).await?;
                continue;
            }
            if !glob::matches(pattern, &child) {
                continue;
            }
            if let Some(hash) = digest_entry(workspace, &child, entry.kind).await? {
                if files.len() >= MAX_PROTECTED_FILES {
                    return Err(wit::CheckerError::Failed(format!(
                        "the contract protects more than {MAX_PROTECTED_FILES} files"
                    )));
                }
                files.insert(child, hash);
            }
        }
        Ok(())
    })
}

async fn digest_entry(
    workspace: &wit::Workspace,
    path: &str,
    kind: read::EntryKind,
) -> Result<Option<ContentHash>, wit::CheckerError> {
    match kind {
        read::EntryKind::File => digest_file(workspace, path).await.map(Some),
        read::EntryKind::Symlink => Ok(Some(ContentHash::of(SYMLINK_MARKER))),
        read::EntryKind::Directory | read::EntryKind::Other => Ok(None),
    }
}

async fn digest_file(workspace: &wit::Workspace, path: &str) -> Result<ContentHash, wit::CheckerError> {
    let file = read::open(at(workspace, path))
        .await
        .map_err(|error| unreadable(path, error))?;
    let mut hasher = ContentHasher::new();
    let mut offset = 0_u64;
    loop {
        let chunk = file
            .read(offset, READ_CHUNK)
            .await
            .map_err(|error| unreadable(path, error))?;
        if chunk.is_empty() {
            return Ok(hasher.finish());
        }
        offset += u64::try_from(chunk.len()).unwrap_or(u64::MAX);
        hasher.update(&chunk);
    }
}

/// How a check's run ended, before it is told as an outcome.
enum Ended {
    Exited(Option<exec::ExitStatus>),
    TimedOut,
}

async fn run_check(workspace: &wit::Workspace, check: &wit::AcceptanceCheck) -> wit::CheckOutcome {
    let started = process::start(exec::Command {
        program: check.program.clone(),
        args: check.args.clone(),
        cwd: Some(workspace.root.clone()),
        env: Vec::new(),
        parent_environment: exec::ParentEnvironment::Kept,
        timeout_millis: Some(check.timeout_millis),
        stdin: None,
    })
    .await;
    let running = match started {
        Ok(running) => running,
        Err(error) => return wit::CheckOutcome::Unavailable(describe(error)),
    };
    let mut events = match running.events() {
        Ok(events) => events,
        Err(error) => {
            running.cancel();
            return wit::CheckOutcome::Unavailable(describe(error));
        }
    };
    let mut output = CheckOutput::default();
    let ended = {
        let collecting = pin!(async {
            loop {
                match events.next().await {
                    Some(Ok(process::Event::Stdout(chunk) | process::Event::Stderr(chunk))) => {
                        output.push(&chunk.bytes);
                    }
                    Some(Ok(process::Event::Exited(status))) => break Some(status),
                    Some(Err(_)) | None => break None,
                }
            }
        });
        // The checker keeps its own clock rather than trusting the host to
        // enforce the timeout, so a check never outlives what the contract
        // allowed it whichever host serves the import.
        let nanos = check.timeout_millis.saturating_mul(1_000_000);
        let deadline = pin!(monotonic_clock::wait_for(nanos));
        match select(collecting, deadline).await {
            Either::Left((status, _)) => Ended::Exited(status),
            Either::Right(_) => Ended::TimedOut,
        }
    };
    let status = match ended {
        Ended::TimedOut => {
            running.cancel();
            return wit::CheckOutcome::TimedOut(output.finish());
        }
        Ended::Exited(Some(status)) => Ok(status),
        Ended::Exited(None) => running.wait().await,
    };
    match status {
        Ok(exec::ExitStatus::Code(0)) => wit::CheckOutcome::Passed,
        Ok(exec::ExitStatus::Code(code)) => wit::CheckOutcome::Failed(wit::FailedCheck {
            code: Some(code),
            tail: output.finish(),
        }),
        Ok(exec::ExitStatus::Signal(_)) => wit::CheckOutcome::Failed(wit::FailedCheck {
            code: None,
            tail: output.finish(),
        }),
        Err(error) => wit::CheckOutcome::Unavailable(describe(error)),
    }
}

fn describe(error: exec::ExecutionError) -> String {
    match error {
        exec::ExecutionError::Denied => {
            "the host refused to start it; only the contract's own commands may run".to_owned()
        }
        exec::ExecutionError::NotFound => "the program was not found".to_owned(),
        exec::ExecutionError::TimedOut => "the host stopped it for running too long".to_owned(),
        exec::ExecutionError::Cancelled => "it was cancelled".to_owned(),
        exec::ExecutionError::Unsupported => "this host cannot run processes".to_owned(),
        exec::ExecutionError::Conflict | exec::ExecutionError::Failed => "the host could not run it".to_owned(),
    }
}
