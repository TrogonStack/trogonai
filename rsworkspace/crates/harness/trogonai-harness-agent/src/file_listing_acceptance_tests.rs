//! Directory listings retain admission, visible limits and honest omission notices.

use super::super::*;
use super::file_read_admission_acceptance_tests::{ObservedFiles, ReadEvidence};
use super::{FileTaskPolicy, run_admitted_file_task};

use std::path::{Path, PathBuf};

use trogonai_harness_contracts::{PermissionAction, PermissionMode};
use trogonai_harness_host::memory::{MemoryFileSystem, OfflineTransport};
use trogonai_harness_host::{
    Capabilities as HostCapabilities, DirectoryTree, FileSystem, Host, NoSecretStore, NoUrlOpener,
};
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::rule::{PermissionRule, PermissionRuleSet};
use trogonai_harness_types::{ToolCall, ToolCallId, ToolName, ToolStatus};

const ALLOWED: &str = "/w/pkg";
const DENIED: &str = "/outside";

#[derive(Clone, Copy)]
enum ListingCase {
    Small,
    Exact,
    Overflow,
    Ignored,
    Denied,
    PolicyDenied,
}

impl ListingCase {
    fn path(self) -> &'static str {
        match self {
            Self::Denied => DENIED,
            Self::PolicyDenied => "blocked",
            _ => "pkg",
        }
    }

    fn files(self) -> MemoryFileSystem {
        let mut files = MemoryFileSystem::new()
            .with_directory(ALLOWED)
            .with_file("/outside/private-first.txt", "outside private bytes\n")
            .with_file("/w/blocked/private-first.txt", "blocked private bytes\n");
        match self {
            Self::Small => {
                files = files
                    .with_file("/w/pkg/alpha.txt", "alpha\n")
                    .with_directory("/w/pkg/nested")
                    .with_link("/w/pkg/linked", "/w/pkg/alpha.txt");
            }
            Self::Exact | Self::Overflow | Self::Ignored => {
                let visible = match self {
                    Self::Exact => 100,
                    Self::Overflow => 101,
                    Self::Ignored => 99,
                    _ => unreachable!(),
                };
                for index in 0..visible {
                    files = files.with_file(format!("/w/pkg/file-{index:03}.txt"), "entry\n");
                }
                if matches!(self, Self::Ignored) {
                    files = files
                        .with_directory("/w/pkg/.git")
                        .with_directory("/w/pkg/node_modules")
                        .with_file("/w/pkg/build", "hidden by exact name\n")
                        .with_directory("/w/pkg/node_modules_backup");
                }
            }
            Self::Denied | Self::PolicyDenied => {}
        }
        files
    }

    fn assert_history(self, messages: &[Message], denial_status: ToolStatus) {
        let calls: Vec<_> = messages
            .iter()
            .filter_map(|message| match message {
                Message::Assistant { tool_calls, .. } if !tool_calls.is_empty() => Some(tool_calls),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].len(), 1);
        assert_eq!(calls[0][0].id.as_str(), "list");
        assert_eq!(calls[0][0].name.as_str(), "list_files");
        let results: Vec<_> = messages
            .iter()
            .filter_map(|message| match message {
                Message::ToolResult {
                    tool_call_id,
                    tool_name,
                    status,
                    content,
                    memory,
                    ..
                } => {
                    assert_eq!(tool_call_id.as_str(), "list");
                    assert_eq!(tool_name.as_str(), "list_files");
                    Some((*status, content, memory))
                }
                _ => None,
            })
            .collect();
        assert_eq!(results.len(), 1);
        let (status, content, memory) = results[0];
        assert!(!content.trim().is_empty());
        if matches!(self, Self::Denied | Self::PolicyDenied) {
            // An external listing is judged by the rules against its absolute
            // path, as an external read is, so the catch-all deny refuses it
            // the way it refuses a blocked directory inside the workspace.
            assert_eq!(status, denial_status, "{content}");
            assert!(trogonai_harness_contracts::is_permission_denied(content), "{content}");
            assert!(content.contains("policy_denied"), "{content}");
            assert!(!content.contains("private-first"));
            assert!(!content.contains("outside private bytes"));
            assert!(!content.contains("blocked private bytes"));
            return;
        }
        assert_eq!(status, ToolStatus::Success, "{content}");
        assert!(
            !memory
                .as_ref()
                .expect("executed listing result metadata")
                .was_truncated(),
            "the explicit entry limit is distinct from byte clipping"
        );
        assert!(content.starts_with("pkg:\n"), "{content}");
        let entries: Vec<_> = content.lines().filter_map(|line| line.strip_prefix("- ")).collect();
        match self {
            Self::Small => {
                assert_eq!(entries.len(), 3);
                for expected in ["alpha.txt", "linked@", "nested/"] {
                    assert!(entries.contains(&expected), "{content}");
                }
                assert!(!content.contains("and more entries"));
            }
            Self::Exact | Self::Overflow => {
                assert_eq!(entries.len(), 100);
                for index in 0..100 {
                    assert!(entries.contains(&format!("file-{index:03}.txt").as_str()), "{content}");
                }
                if matches!(self, Self::Overflow) {
                    assert!(
                        content.ends_with("... and more entries (showing first 100)\n"),
                        "{content}"
                    );
                    assert!(!entries.contains(&"file-100.txt"));
                } else {
                    assert!(!content.contains("and more entries"), "{content}");
                }
            }
            Self::Ignored => {
                assert_eq!(entries.len(), 100);
                assert!(entries.contains(&"node_modules_backup/"));
                for hidden in [".git/", "node_modules/", "build"] {
                    assert!(!entries.contains(&hidden), "{content}");
                }
                assert!(!content.contains("and more entries"), "{content}");
            }
            Self::Denied | Self::PolicyDenied => unreachable!(),
        }
    }
}

struct ListingProvider {
    case: ListingCase,
    requests: Mutex<Vec<ProviderRequest>>,
}

#[async_trait]
impl StreamProvider for ListingProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let mut requests = self.requests.lock().unwrap();
        assert!(requests.len() < 2, "no retry after a settled listing result");
        assert!(request.tools.iter().any(|tool| tool.name.as_str() == "list_files"));
        let completion = if requests.is_empty() {
            ProviderCompletion {
                tool_calls: vec![ToolCall::local(
                    ToolCallId::new("list").unwrap(),
                    ToolName::new("list_files").unwrap(),
                    serde_json::json!({"path":self.case.path()}).to_string(),
                )],
                ..answering(None, FinishReason::ToolCalls)
            }
        } else {
            assert!(request.messages.starts_with(&requests[0].messages));
            self.case.assert_history(&request.messages, ToolStatus::Denied);
            answering(Some("The directory listing result was checked."), FinishReason::Stop)
        };
        requests.push(request);
        let mut events = Vec::new();
        if let Some(content) = &completion.content {
            events.push(Ok(StreamEvent::Content(content.clone())));
        }
        events.push(Ok(StreamEvent::Finished(Box::new(completion))));
        Ok(Box::pin(futures_util::stream::iter(events)))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn run_listing(case: ListingCase) {
    let mut rig = Rig::new();
    rig.scope = Scope::interactive("/w");
    let config = a_config();
    let mut job = a_named_job();
    job.prompt = "List the requested directory and report the result.".into();
    job.permission.mode = PermissionMode::Ask;
    let files = case.files();
    let probes = Arc::new(Mutex::new(ReadEvidence::default()));
    let observed = Arc::new(ObservedFiles {
        files: files.clone(),
        evidence: Arc::clone(&probes),
    });
    rig.registry = crate::turn_execution::tests::registry_with_file_tools_over(&observed, "/w");
    let host = Host::builder(
        HostCapabilities::SANDBOXED,
        Arc::new(FixedClock::new()),
        Arc::clone(&observed) as Arc<dyn FileSystem>,
        Arc::new(OfflineTransport),
        Arc::new(NoSecretStore),
        Arc::new(NoUrlOpener),
    )
    .with_directories(Arc::clone(&observed) as Arc<dyn DirectoryTree>)
    .build();
    let policy = FileTaskPolicy {
        host,
        directories: observed,
        rules: PermissionRuleSet::new(vec![
            PermissionRule::new("*", "*", PermissionAction::Deny),
            PermissionRule::new("list_files", ".", PermissionAction::Allow),
            PermissionRule::new("list_files", "pkg", PermissionAction::Allow),
            PermissionRule::new("list_files", "pkg/**", PermissionAction::Allow),
        ]),
        grants: SessionGrants::new(),
    };
    let provider = Arc::new(ListingProvider {
        case,
        requests: Mutex::default(),
    });
    assert_eq!(
        run_admitted_file_task(&rig, &config, &job, &files, provider.clone(), policy),
        0
    );
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(rig.said.text().contains("The directory listing result was checked."));
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    let restored =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .unwrap();
    let mut history = Vec::new();
    trogonai_harness_session::append_history_messages(&mut history, &[restored]);
    case.assert_history(&history, ToolStatus::Denied);
    let probes = probes.lock().unwrap();
    assert!(
        probes.probes.iter().all(|path| [DENIED, "/w/blocked"]
            .iter()
            .all(|root| { !path.starts_with(root) || path == Path::new(root) })),
        "{probes:?}"
    );
    assert!(probes.path_reads.is_empty(), "{probes:?}");
    assert!(probes.child_reads.is_empty(), "{probes:?}");
    assert!(probes.opened.is_empty(), "{probes:?}");
    assert!(probes.held_reads.is_empty(), "{probes:?}");
    if matches!(case, ListingCase::Denied | ListingCase::PolicyDenied) {
        assert!(probes.listed.is_empty(), "{probes:?}");
    } else {
        assert_eq!(probes.listed, [PathBuf::from(ALLOWED)]);
    }
    assert_eq!(
        files.snapshot("/outside/private-first.txt").as_deref(),
        Some("outside private bytes\n")
    );
    assert_eq!(
        files.snapshot("/w/blocked/private-first.txt").as_deref(),
        Some("blocked private bytes\n")
    );
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_allowed_small_listing_reaches_the_next_request_and_durable_history() {
    run_listing(ListingCase::Small);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn exactly_a_hundred_visible_entries_do_not_report_false_omission() {
    run_listing(ListingCase::Exact);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_hundred_and_one_entries_report_the_visible_limit_without_claiming_full_coverage() {
    run_listing(ListingCase::Overflow);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn ignored_names_do_not_spend_visible_slots_or_trigger_false_omission() {
    run_listing(ListingCase::Ignored);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_denied_external_listing_never_enumerates_or_probes_child_entries() {
    run_listing(ListingCase::Denied);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn configured_policy_denial_prevents_listing_or_probing_an_in_workspace_directory() {
    run_listing(ListingCase::PolicyDenied);
}
