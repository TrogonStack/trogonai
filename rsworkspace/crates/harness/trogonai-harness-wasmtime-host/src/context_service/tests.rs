//! Unit tests.

use super::*;
use async_trait::async_trait;
use std::sync::atomic::{AtomicUsize, Ordering};
use trogonai_harness_agent::context_contract::ProviderLimits;
use trogonai_harness_config::{Limit, LimitSource, Resolved};
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_permissions::command_effect::TargetOs;

#[derive(Debug)]
struct EchoProvider;

#[async_trait]
impl HostContextProvider for EchoProvider {
    async fn gather(&self, input: &InitialContextInput<'_>) -> StructuredProviderContext {
        let content = format!("turn:{}", input.turn.as_bytes()[0]);
        StructuredProviderContext {
            context: ProviderContext {
                unavailable_sources: Vec::new(),
                source_stamps: Vec::new(),
                content: Some(content.clone()),
                delivered_sources: vec!["/workspace/AGENTS.md".to_owned()],
                evaluated_endpoints: vec![input.workspace_root.display().to_string()],
                ..ProviderContext::default()
            },
            included: vec![trogonai_harness_agent::project_context::IncludedInstructionMetadata {
                source: "/workspace/AGENTS.md".to_owned(),
                scope: trogonai_harness_agent::project_context::InstructionScopeMetadata::Workspace,
                content_revision: [7; 32],
                start_byte: 0,
                end_byte: content.len(),
                included_bytes: content.len(),
            }],
            omissions: vec![ContextOmissionInput {
                source: "/workspace/missing/AGENTS.md".to_owned(),
                reason: OmissionReason::Unreadable,
            }],
            truncations: vec![trogonai_harness_agent::project_context::InstructionTruncationMetadata {
                source: "/workspace/AGENTS.md".to_owned(),
                observed_bytes: 20,
                included_bytes: content.len(),
            }],
            home_root: None,
        }
    }

    async fn select(&self, _input: &LaterContextInput<'_>) -> StructuredProviderContext {
        StructuredProviderContext::default()
    }
}

fn service() -> ContextService {
    let host = Arc::new(memory_host(MemoryFileSystem::new().with_directory("/workspace")));
    ContextService::with_provider(
        Arc::new(EchoProvider),
        PathBuf::from("/workspace"),
        crate::core::trogonstack::trogonai::workspace::WorkspaceInfo {
            root: "/workspace".to_owned(),
            cwd: "/workspace".to_owned(),
            home: "/home/test".to_owned(),
            git_available: false,
            ephemeral: true,
            permission: crate::core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
        },
        host,
        Arc::new(MapEnvironment::default()),
        ContextLimits::default(),
        true,
    )
}

fn discovery_service(files: MemoryFileSystem, home: Option<&str>) -> ContextService {
    let host = Arc::new(memory_host(files));
    let environment: Arc<dyn Environment> = Arc::new(MapEnvironment::default());
    let provider = Arc::new(DefaultContextProvider::new(
        Arc::clone(&host),
        Arc::clone(&environment),
        Arc::new(Tracer::disabled()),
        TargetOs::Other,
        home.map(str::to_owned),
    ));
    ContextService::active(
        provider,
        PathBuf::from("/workspace"),
        crate::core::trogonstack::trogonai::workspace::WorkspaceInfo {
            root: "/workspace".to_owned(),
            cwd: "/workspace".to_owned(),
            home: home.unwrap_or("").to_owned(),
            git_available: false,
            ephemeral: true,
            permission: crate::core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
        },
        host,
        environment,
    )
}

fn request() -> wit::InitialInstructionRequest {
    wit::InitialInstructionRequest {
        targets: Vec::new(),
        upstream_omissions: Vec::new(),
        upstream_omission_overflow: None,
    }
}

#[tokio::test]
async fn concurrent_turns_keep_independent_delivery_ledgers() {
    let service = service();
    let first = service.open().expect("first turn");
    let second = service.open().expect("second turn");
    let (first_selection, second_selection) = tokio::join!(
        service.gather_initial(first, request()),
        service.gather_initial(second, request()),
    );
    let first_revision = service
        .acknowledge(first_selection.expect("first selection"))
        .expect("first acknowledgment");
    let second_revision = service
        .acknowledge(second_selection.expect("second selection"))
        .expect("second acknowledgment");

    assert_eq!(first_revision.value, second_revision.value);
    assert!(service.select(first, Vec::new()).await.is_ok());
    assert!(service.select(second, Vec::new()).await.is_ok());
}

#[tokio::test]
async fn stale_acknowledgment_conflicts_and_success_is_idempotent() {
    let service = service();
    let turn = service.open().expect("turn");
    let first = service.gather_initial(turn, request()).await.expect("first selection");
    let stale = service
        .gather_initial(turn, request())
        .await
        .expect("reused frozen selection");

    let committed = service.acknowledge(first).expect("acknowledged");
    assert_eq!(service.acknowledge(first).expect("idempotent").value, committed.value);
    assert!(matches!(service.acknowledge(stale), Err(wit::ContextError::Conflict)));
}

#[tokio::test]
async fn busy_turn_rejects_acknowledgment_without_advancing_the_ledger() {
    let service = service();
    let turn = service.open().expect("turn");
    let selection = service.gather_initial(turn, request()).await.expect("selection");
    let active = service.active_service().expect("active service");
    let state = turn_state(active, turn).expect("turn state");
    let guard = state.lock().await;

    assert!(matches!(
        service.acknowledge(selection),
        Err(wit::ContextError::Conflict)
    ));
    assert_eq!(guard.revision, 0);
    assert!(!guard.initial_acknowledged);
    drop(guard);

    assert_eq!(
        service.acknowledge(selection).expect("retry commits once").value,
        revision(1).value
    );
}

#[tokio::test]
async fn production_discovery_preserves_empty_blank_and_symlink_semantics() {
    struct Case {
        name: &'static str,
        files: MemoryFileSystem,
        expected_text: Option<&'static str>,
        expected_omission: Option<wit::OmissionReason>,
    }

    let cases = [
        Case {
            name: "empty",
            files: MemoryFileSystem::new().with_directory("/workspace"),
            expected_text: None,
            expected_omission: None,
        },
        Case {
            name: "blank",
            files: MemoryFileSystem::new().with_file("/workspace/AGENTS.md", " \n\t"),
            expected_text: None,
            expected_omission: None,
        },
        Case {
            name: "contained symlink",
            files: MemoryFileSystem::new()
                .with_file("/workspace/rules.md", "Contained rule.\n")
                .with_link("/workspace/AGENTS.md", "/workspace/rules.md"),
            expected_text: Some("Contained rule."),
            expected_omission: None,
        },
        Case {
            name: "escaping symlink",
            files: MemoryFileSystem::new()
                .with_file("/private/rules.md", "Escaped rule.\n")
                .with_link("/workspace/AGENTS.md", "/private/rules.md"),
            expected_text: None,
            expected_omission: Some(wit::OmissionReason::Symlink),
        },
        Case {
            name: "unreadable",
            files: MemoryFileSystem::new()
                .with_file("/workspace/AGENTS.md", "Unreadable rule.\n")
                .with_refused("/workspace/AGENTS.md"),
            expected_text: None,
            expected_omission: Some(wit::OmissionReason::Unreadable),
        },
    ];

    for case in cases {
        let service = discovery_service(case.files, Some("/home/test"));
        let turn = service.open().expect("turn");
        let selection = service.gather_initial(turn, request()).await.expect("selection");
        let batch = service.read(selection).expect("batch");
        match case.expected_text {
            Some(expected) => assert!(
                batch
                    .model_context
                    .as_deref()
                    .is_some_and(|text| text.contains(expected))
            ),
            None => assert!(batch.included.is_empty()),
        }
        if let Some(reason) = case.expected_omission {
            assert!(
                batch.omissions.iter().any(|one| one.reason == reason),
                "{}: expected {reason:?}, got {:?}",
                case.name,
                batch.omissions.iter().map(|one| one.reason).collect::<Vec<_>>()
            );
        }
    }
}

#[tokio::test]
async fn later_selection_and_reconstruction_do_not_reuse_stale_handles() {
    let files = MemoryFileSystem::new()
        .with_file("/workspace/AGENTS.md", "Workspace rule.\n")
        .with_file("/workspace/src/AGENTS.md", "Source rule.\n");
    let service = discovery_service(files, Some("/home/test"));
    let first_turn = service.open().expect("first turn");
    let initial = service
        .gather_initial(first_turn, request())
        .await
        .expect("initial selection");
    service.acknowledge(initial).expect("initial acknowledgment");
    let later = service
        .select(
            first_turn,
            vec![wit::InstructionTarget {
                path: wit::RelativePath {
                    value: "src/main.rs".to_owned(),
                },
                kind: wit::TargetKind::File,
            }],
        )
        .await
        .expect("later selection");
    let later_batch = service.read(later).expect("later batch");
    assert!(
        later_batch
            .model_context
            .as_deref()
            .is_some_and(|text| text.contains("Source rule."))
    );

    service.drop_turn(first_turn);
    assert!(matches!(service.read(later), Err(wit::ContextError::Conflict)));
    let resumed = service.open().expect("reconstructed turn");
    let reconstructed = service
        .gather_initial(resumed, request())
        .await
        .expect("reconstructed selection");
    assert!(
        service
            .read(reconstructed)
            .expect("reconstructed batch")
            .model_context
            .as_deref()
            .is_some_and(|text| text.contains("Workspace rule."))
    );
}

#[tokio::test]
async fn selection_exposes_structured_provenance_without_model_text_parsing() {
    let service = service();
    let turn = service.open().expect("turn");
    let selection = service.gather_initial(turn, request()).await.expect("selection");
    let batch = service.read(selection).expect("batch");

    assert_eq!(batch.included.len(), 1);
    assert_eq!(batch.included[0].source.label, "AGENTS.md");
    assert!(matches!(batch.included[0].scope, wit::InstructionScope::Workspace));
    assert_eq!(batch.included[0].content_revision.value, vec![7; 32]);
    assert_eq!(batch.included[0].span.start_byte, 0);
    assert_eq!(batch.evaluated_targets.len(), 0);
    assert_eq!(batch.omissions.len(), 1);
    assert!(matches!(batch.omissions[0].reason, wit::OmissionReason::Unreadable));
    assert_eq!(batch.truncations.len(), 1);
    assert_eq!(batch.truncations[0].observed_bytes, 20);
}

#[test]
fn target_normalization_rejects_authority_escape() {
    let target = wit::InstructionTarget {
        path: wit::RelativePath {
            value: "../private/AGENTS.md".to_owned(),
        },
        kind: wit::TargetKind::File,
    };
    assert!(matches!(
        normalize_targets(Path::new("/workspace"), &[target]),
        Err(wit::ContextError::InvalidTarget)
    ));
}

#[tokio::test]
async fn host_adapter_keeps_global_home_link_authority_out_of_project_rules() {
    let files = MemoryFileSystem::new()
        .with_file("/home/dev/dotfiles/rules.md", "SHARED_GLOBAL_RULE\n")
        .with_link("/home/dev/.trogonai-agent/AGENTS.md", "/home/dev/dotfiles/rules.md")
        .with_link("/home/dev/repo/AGENTS.md", "/home/dev/dotfiles/rules.md");
    let (native, host) = compare(files, "/home/dev/repo", Some("/home/dev"), ContextLimits::default()).await;
    let text = host.model_context.as_deref().expect("global rule");
    assert_eq!(native.content.as_deref(), Some(text));
    assert_eq!(text.matches("SHARED_GLOBAL_RULE").count(), 1);
    assert_eq!(host.included.len(), 1);
    assert_eq!(host.included[0].source.label, "~/.trogonai-agent/AGENTS.md");
    assert!(matches!(host.included[0].scope, wit::InstructionScope::Global));
    assert!(
        host.omissions.iter().any(|omission| {
            omission.source.label == "AGENTS.md" && omission.reason == wit::OmissionReason::Symlink
        })
    );
    assert!(!text.contains("/home/dev/dotfiles/rules.md"));

    let escaped = MemoryFileSystem::new()
        .with_file("/outside/rules.md", "OUTSIDE_GLOBAL_RULE\n")
        .with_directory("/home/dev/repo")
        .with_link("/home/dev/.trogonai-agent/AGENTS.md", "/outside/rules.md");
    let (_, host) = compare(escaped, "/home/dev/repo", Some("/home/dev"), ContextLimits::default()).await;
    assert!(host.included.is_empty());
    assert!(host.omissions.iter().any(|omission| {
        omission.source.label == "~/.trogonai-agent/AGENTS.md" && omission.reason == wit::OmissionReason::Symlink
    }));
    assert!(
        !host
            .model_context
            .as_deref()
            .unwrap_or_default()
            .contains("OUTSIDE_GLOBAL_RULE")
    );
}

#[tokio::test]
async fn host_adapter_matches_native_instruction_fixtures() {
    let nested = MemoryFileSystem::new()
        .with_file("/home/dev/.trogonai-agent/AGENTS.md", "Always sign your commits.\n")
        .with_file("/home/dev/repo/AGENTS.md", "Run the tests before pushing.\n");
    let (native, host) = compare(nested, "/home/dev/repo", Some("/home/dev"), ContextLimits::default()).await;
    let text = host.model_context.as_deref().expect("nested rules");
    assert_eq!(native.content.as_deref(), Some(text));
    let global = text.find("Always sign your commits.").expect("global");
    let project = text.find("Run the tests before pushing.").expect("project");
    assert!(global < project, "{text}");
    assert_eq!(
        host.included
            .iter()
            .map(|item| item.source.label.as_str())
            .collect::<Vec<_>>(),
        vec!["~/.trogonai-agent/AGENTS.md", "AGENTS.md"]
    );

    let outside = MemoryFileSystem::new()
        .with_file("/home/dev/.trogonai-agent/AGENTS.md", "Always sign your commits.\n")
        .with_file("/srv/build/AGENTS.md", "Build rule.\n");
    let (native, host) = compare(outside, "/srv/build", Some("/home/dev"), ContextLimits::default()).await;
    assert_eq!(native.content, host.model_context);
    assert!(
        host.omissions
            .iter()
            .any(|item| item.reason == wit::OmissionReason::WorkspaceOutsideHome)
    );

    let empty = MemoryFileSystem::new().with_directory("/workspace");
    let (native, host) = compare(empty, "/workspace", Some("/home/test"), ContextLimits::default()).await;
    assert_eq!(native.content, host.model_context);
    assert!(host.included.is_empty());
    assert!(
        host.omissions
            .iter()
            .any(|item| item.reason == wit::OmissionReason::HomeUnavailable)
    );

    let blank = MemoryFileSystem::new().with_file("/workspace/AGENTS.md", " \n\t");
    let (native, host) = compare(blank, "/workspace", Some("/home/test"), ContextLimits::default()).await;
    assert_eq!(native.content, host.model_context);
    assert!(host.included.is_empty());

    let unavailable = MemoryFileSystem::new().with_file("/workspace/AGENTS.md", "Workspace rule.\n");
    let (native, host) = compare(unavailable, "/workspace", None, ContextLimits::default()).await;
    assert_eq!(native.content, host.model_context);
    assert!(
        host.omissions
            .iter()
            .any(|item| item.reason == wit::OmissionReason::HomeUnavailable)
    );

    let contained = MemoryFileSystem::new()
        .with_file("/workspace/rules.md", "Contained rule.\n")
        .with_link("/workspace/AGENTS.md", "/workspace/rules.md");
    let (native, host) = compare(contained, "/workspace", Some("/home/test"), ContextLimits::default()).await;
    assert_eq!(native.content, host.model_context);
    assert!(
        host.model_context
            .as_deref()
            .is_some_and(|text| text.contains("Contained rule."))
    );

    let escaping = MemoryFileSystem::new()
        .with_file("/private/rules.md", "Escaped rule.\n")
        .with_link("/workspace/AGENTS.md", "/private/rules.md");
    let (native, host) = compare(escaping, "/workspace", Some("/home/test"), ContextLimits::default()).await;
    assert_eq!(native.content, host.model_context);
    assert!(
        host.omissions
            .iter()
            .any(|item| item.reason == wit::OmissionReason::Symlink)
    );
    assert!(!host.model_context.as_deref().unwrap_or("").contains("Escaped rule."));

    let mut limits = ContextLimits::default();
    limits.set(
        Name::ProjectInstructionFileBytes,
        Resolved {
            limit: Limit::Bytes(20),
            source: LimitSource::CommandLine,
        },
    );
    let long = MemoryFileSystem::new().with_file("/workspace/AGENTS.md", "first line kept\nsecond line dropped\n");
    let (native, host) = compare(long, "/workspace", Some("/home/test"), limits).await;
    assert_eq!(native.content, host.model_context);
    let text = host.model_context.as_deref().expect("truncated rule");
    assert!(text.contains("first line kept"), "{text}");
    assert!(!text.contains("second line dropped"), "{text}");
    assert_eq!(host.truncations.len(), 1);
}

async fn compare(
    files: MemoryFileSystem,
    root: &str,
    home: Option<&str>,
    limits: ContextLimits,
) -> (ProviderContext, wit::InstructionBatch) {
    compare_request(files, root, home, limits, request()).await
}

async fn compare_request(
    files: MemoryFileSystem,
    root: &str,
    home: Option<&str>,
    limits: ContextLimits,
    request: wit::InitialInstructionRequest,
) -> (ProviderContext, wit::InstructionBatch) {
    let environment: Arc<dyn Environment> = Arc::new(MapEnvironment::default());
    let native = Arc::new(DefaultContextProvider::new(
        Arc::new(memory_host(files.clone())),
        Arc::clone(&environment),
        Arc::new(Tracer::disabled()),
        TargetOs::Other,
        home.map(str::to_owned),
    ));
    let targets = normalize_targets(Path::new(root), &request.targets).expect("targets");
    let omissions = request
        .upstream_omissions
        .iter()
        .map(|omission| ContextOmissionInput {
            source: bounded_label(&omission.source_label),
            reason: omission_reason_from_wit(omission.reason),
        })
        .collect::<Vec<_>>();
    let omission_summary = request
        .upstream_omission_overflow
        .as_ref()
        .map(omission_summary_from_wit)
        .transpose()
        .expect("overflow summary");
    let structured = native
        .gather(&InitialContextInput {
            turn: trogonai_harness_agent::context_contract::ContextTurnId::from_parts("native", "1"),
            workspace_root: Path::new(root),
            access_scope: None,
            targets: &targets,
            omissions: &omissions,
            omission_summary,
            context_limits: &limits,
            bounded_reconstruction: false,
        })
        .await;
    let host = Arc::new(memory_host(files));
    let service = ContextService::with_provider(
        native as Arc<dyn HostContextProvider>,
        PathBuf::from(root),
        crate::core::trogonstack::trogonai::workspace::WorkspaceInfo {
            root: root.to_owned(),
            cwd: root.to_owned(),
            home: home.unwrap_or("").to_owned(),
            git_available: false,
            ephemeral: true,
            permission: crate::core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
        },
        host,
        environment,
        limits,
        true,
    );
    let turn = service.open().expect("turn");
    let selection = service.gather_initial(turn, request).await.expect("selection");
    let batch = service.read(selection).expect("batch");
    (structured.context, batch)
}

#[test]
fn an_upstream_total_limit_is_not_reported_as_a_selection_cap() {
    assert_eq!(
        omission_reason_from_wit(wit::OmissionReason::TotalLimit),
        OmissionReason::TotalLimit
    );
    assert_eq!(OmissionReason::TotalLimit.label(), "total limit");
    assert_eq!(OmissionReason::TotalLimit.index(), 8);
}

#[tokio::test]
async fn disabled_discovery_does_not_probe_and_inactive_service_is_unavailable() {
    let probes = Arc::new(AtomicUsize::new(0));
    let provider = Arc::new(CountingProvider {
        probes: Arc::clone(&probes),
    });
    let host = Arc::new(memory_host(
        MemoryFileSystem::new().with_file("/workspace/AGENTS.md", "Should not be read.\n"),
    ));
    let service = ContextService::with_provider(
        provider,
        PathBuf::from("/workspace"),
        crate::core::trogonstack::trogonai::workspace::WorkspaceInfo {
            root: "/workspace".to_owned(),
            cwd: "/workspace".to_owned(),
            home: "/home/test".to_owned(),
            git_available: false,
            ephemeral: true,
            permission: crate::core::trogonstack::trogonai::workspace::CommandPermission::Prompt,
        },
        host,
        Arc::new(MapEnvironment::default()),
        ContextLimits::default(),
        false,
    );
    let turn = service.open().expect("turn");
    let policy = service.policy(turn).expect("policy");
    assert!(!policy.enabled);
    assert_eq!(policy.filename_order, vec!["AGENTS.md".to_owned()]);
    let selection = service.gather_initial(turn, request()).await.expect("empty selection");
    let batch = service.read(selection).expect("batch");
    assert_eq!(batch.model_context, None);
    assert!(batch.included.is_empty());
    service.acknowledge(selection).expect("empty acknowledgment");
    let later = service
        .select(turn, Vec::new())
        .await
        .expect("disabled later selection");
    assert_eq!(service.read(later).expect("later").model_context, None);
    assert_eq!(probes.load(Ordering::SeqCst), 0);

    assert!(matches!(
        ContextService::default().open(),
        Err(wit::ContextError::Unavailable)
    ));
}

#[tokio::test]
async fn host_adapter_covers_limits_roots_overflow_and_delivery() {
    let filenames = MemoryFileSystem::new()
        .with_file("/workspace/AGENTS.md", "Project rule.\n")
        .with_file("/workspace/CLAUDE.md", "Claude rule.\n")
        .with_file("/other/AGENTS.md", "Other root.\n");
    let (native, host) = compare(filenames, "/workspace", Some("/home/test"), ContextLimits::default()).await;
    assert_eq!(native.content, host.model_context);
    let text = host.model_context.as_deref().expect("project rule");
    assert!(text.contains("Project rule."), "{text}");
    assert!(!text.contains("Claude rule."), "{text}");
    assert!(!text.contains("Other root."), "{text}");
    let policy_service = discovery_service(MemoryFileSystem::new().with_directory("/workspace"), Some("/home/test"));
    let policy_turn = policy_service.open().expect("turn");
    assert_eq!(
        policy_service.policy(policy_turn).expect("policy").filename_order,
        vec!["AGENTS.md".to_owned()]
    );

    let mut total = ContextLimits::default();
    total.set(
        Name::ProjectInstructionsTotalBytes,
        Resolved {
            limit: Limit::Bytes(1200),
            source: LimitSource::CommandLine,
        },
    );
    let capped = MemoryFileSystem::new()
        .with_file("/home/dev/.trogonai-agent/AGENTS.md", "g".repeat(400))
        .with_file("/home/dev/repo/AGENTS.md", "p".repeat(400))
        .with_file("/home/dev/repo/crates/AGENTS.md", "c".repeat(400));
    let total_request = wit::InitialInstructionRequest {
        targets: vec![directory_target("crates")],
        ..request()
    };
    let (native, host) = compare_request(capped, "/home/dev/repo", Some("/home/dev"), total, total_request).await;
    assert_eq!(native.content, host.model_context);
    let text = host.model_context.as_deref().expect("capped rules");
    assert!(text.contains(&"g".repeat(400)), "{text}");
    assert!(text.contains("context_limit"), "{text}");

    let mut crowded = MemoryFileSystem::new();
    let mut targets = Vec::new();
    for index in 0..ProviderLimits::SCOPED_RULES + 2 {
        let directory = format!("crate{index:03}");
        crowded = crowded.with_file(
            format!("/home/dev/repo/{directory}/AGENTS.md"),
            format!("Rule {index}.\n"),
        );
        targets.push(directory_target(&directory));
    }
    let (native, host) = compare_request(
        crowded,
        "/home/dev/repo",
        Some("/home/dev"),
        ContextLimits::default(),
        wit::InitialInstructionRequest { targets, ..request() },
    )
    .await;
    assert_eq!(native.content, host.model_context);
    let text = host.model_context.as_deref().expect("capped selection");
    assert_eq!(text.matches("reason=\"selection cap\"").count(), 2, "{text}");
    assert_eq!(
        host.omissions
            .iter()
            .filter(|item| item.reason == wit::OmissionReason::SelectionCap)
            .count(),
        2
    );

    let mut omissions = Vec::new();
    for index in 0..ProviderLimits::PROJECT_OMISSION_RECORDS + 8 {
        omissions.push(wit::UpstreamOmission {
            source_label: format!("upstream-{index}"),
            reason: wit::OmissionReason::Unreadable,
        });
    }
    let overflow = wit::InitialInstructionRequest {
        upstream_omissions: omissions,
        upstream_omission_overflow: Some(wit::OmissionSummary {
            counts: vec![wit::OmissionCount {
                reason: wit::OmissionReason::Oversized,
                count: 3,
            }],
            digest: wit::Revision { value: vec![9; 32] },
        }),
        ..request()
    };
    let (native, host) = compare_request(
        MemoryFileSystem::new().with_directory("/workspace"),
        "/workspace",
        Some("/home/test"),
        ContextLimits::default(),
        overflow,
    )
    .await;
    assert_eq!(native.content, host.model_context);
    let text = host.model_context.as_deref().expect("omission summary");
    assert!(text.contains("project-rules-omitted-summary"), "{text}");
    assert_eq!(host.omission_overflow.len(), 1);
    assert!(matches!(
        host.omission_overflow[0].origin,
        wit::DiagnosticOrigin::Upstream
    ));
    assert!(
        host.omissions.iter().any(|item| {
            item.origin == wit::DiagnosticOrigin::Upstream && item.source.label.starts_with("upstream-")
        })
    );

    let service = discovery_service(
        MemoryFileSystem::new().with_file("/workspace/AGENTS.md", "Workspace rule.\n"),
        Some("/home/test"),
    );
    let turn = service.open().expect("turn");
    let initial = service.gather_initial(turn, request()).await.expect("initial");
    service.acknowledge(initial).expect("initial ack");
    let empty_target = vec![file_target("src/lib.rs")];
    let empty = service
        .select(turn, empty_target.clone())
        .await
        .expect("empty endpoint");
    let empty_batch = service.read(empty).expect("empty batch");
    assert!(empty_batch.included.is_empty());
    service.acknowledge(empty).expect("empty endpoint acknowledgment");
    let repeated = service
        .select(turn, empty_target)
        .await
        .expect("repeated empty endpoint");
    assert!(service.read(repeated).expect("repeated").included.is_empty());

    let nested = discovery_service(
        MemoryFileSystem::new()
            .with_file("/workspace/AGENTS.md", "Workspace rule.\n")
            .with_file("/workspace/src/AGENTS.md", "Source rule.\n"),
        Some("/home/test"),
    );
    let turn = nested.open().expect("turn");
    let initial = nested.gather_initial(turn, request()).await.expect("initial");
    nested.acknowledge(initial).expect("ack");
    let probe = nested
        .select(turn, vec![file_target("src/lib.rs")])
        .await
        .expect("probe");
    assert!(
        nested
            .read(probe)
            .expect("probe batch")
            .model_context
            .as_deref()
            .is_some_and(|text| text.contains("Source rule."))
    );
    nested.drop_selection(probe);
    let again = nested
        .select(turn, vec![file_target("src/lib.rs")])
        .await
        .expect("probe was not delivered");
    assert!(
        nested
            .read(again)
            .expect("second probe")
            .model_context
            .as_deref()
            .is_some_and(|text| text.contains("Source rule."))
    );

    nested.drop_turn(turn);
    assert!(matches!(nested.read(again), Err(wit::ContextError::Conflict)));
    let resumed = nested.open().expect("resumed");
    let reconstructed = nested.gather_initial(resumed, request()).await.expect("reconstructed");
    assert!(
        nested
            .read(reconstructed)
            .expect("reconstructed batch")
            .model_context
            .as_deref()
            .is_some_and(|text| text.contains("Workspace rule.") && !text.contains("Source rule."))
    );
}

fn directory_target(path: &str) -> wit::InstructionTarget {
    wit::InstructionTarget {
        path: wit::RelativePath { value: path.to_owned() },
        kind: wit::TargetKind::Directory,
    }
}

fn file_target(path: &str) -> wit::InstructionTarget {
    wit::InstructionTarget {
        path: wit::RelativePath { value: path.to_owned() },
        kind: wit::TargetKind::File,
    }
}

struct CountingProvider {
    probes: Arc<std::sync::atomic::AtomicUsize>,
}

#[async_trait]
impl HostContextProvider for CountingProvider {
    async fn gather(&self, _input: &InitialContextInput<'_>) -> StructuredProviderContext {
        self.probes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        StructuredProviderContext {
            context: ProviderContext {
                unavailable_sources: Vec::new(),
                source_stamps: Vec::new(),
                content: Some("probed".to_owned()),
                ..ProviderContext::default()
            },
            ..StructuredProviderContext::default()
        }
    }

    async fn select(&self, _input: &LaterContextInput<'_>) -> StructuredProviderContext {
        self.probes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        StructuredProviderContext {
            context: ProviderContext {
                unavailable_sources: Vec::new(),
                source_stamps: Vec::new(),
                content: Some("selected".to_owned()),
                ..ProviderContext::default()
            },
            ..StructuredProviderContext::default()
        }
    }
}
#[tokio::test]
async fn typed_withdrawal_requires_missing_source_and_committed_acknowledgment() {
    let files = MemoryFileSystem::new().with_file("/workspace/src/AGENTS.md", "Source rule.");
    let service = discovery_service(files.clone(), Some("/home/test"));
    let turn = service.open().unwrap();
    let initial = service.gather_initial(turn, request()).await.unwrap();
    service.acknowledge(initial).unwrap();
    let original = service.select(turn, vec![file_target("src/lib.rs")]).await.unwrap();
    let batch = service.read(original).unwrap();
    let included = &batch.included[0];
    let prior = wit::InstructionSourceStamp {
        source_id: included.source.id.clone(),
        content_revision: included.content_revision.clone(),
    };
    service.acknowledge(original).unwrap();
    files.remove(Path::new("/workspace/src/AGENTS.md")).await.unwrap();
    let later = || wit::LaterInstructionRequest {
        targets: vec![file_target("src/lib.rs")],
        prior_source_stamps: vec![prior.clone()],
    };
    let selected = service.select_request(turn, later()).await.unwrap();
    let missing = service.read(selected).unwrap();
    assert_eq!(missing.unavailable_sources.len(), 1);
    assert_eq!(missing.unavailable_sources[0].source_id, prior.source_id);
    assert_eq!(
        missing.unavailable_sources[0].content_revision.value,
        prior.content_revision.value
    );
    let state = turn_state(service.active_service().unwrap(), turn).unwrap();
    assert!(
        state
            .lock()
            .await
            .delivered_sources
            .iter()
            .any(|source| source == "/workspace/src/AGENTS.md")
    );
    service.drop_selection(selected);
    assert!(
        state
            .lock()
            .await
            .delivered_sources
            .iter()
            .any(|source| source == "/workspace/src/AGENTS.md")
    );
    let selected = service.select_request(turn, later()).await.unwrap();
    let revision = service.acknowledge(selected).unwrap();
    assert_eq!(service.acknowledge(selected).unwrap().value, revision.value);
    assert!(
        !state
            .lock()
            .await
            .delivered_sources
            .iter()
            .any(|source| source == "/workspace/src/AGENTS.md")
    );
}

#[tokio::test]
async fn unreadable_sources_and_unrelated_or_hostile_ids_do_not_withdraw_authority() {
    let files = MemoryFileSystem::new()
        .with_file("/workspace/src/AGENTS.md", "Source rule.")
        .with_refused("/workspace/src/AGENTS.md")
        .with_file("/workspace/other/AGENTS.md", "Other scoped rule.");
    let service = discovery_service(files, Some("/home/test"));
    let turn = service.open().unwrap();
    let initial = service.gather_initial(turn, request()).await.unwrap();
    service.acknowledge(initial).unwrap();
    let source_id = safe_source(service.active_service().unwrap(), None, "/workspace/src/AGENTS.md").id;
    let stamp = |source_id| wit::InstructionSourceStamp {
        source_id,
        content_revision: wit::Revision { value: vec![7; 32] },
    };
    let selected = service
        .select_request(
            turn,
            wit::LaterInstructionRequest {
                targets: vec![file_target("src/lib.rs")],
                prior_source_stamps: vec![stamp(source_id.clone())],
            },
        )
        .await
        .unwrap();
    let unreadable = service.read(selected).unwrap();
    assert!(unreadable.unavailable_sources.is_empty());
    assert!(
        unreadable
            .omissions
            .iter()
            .any(|omission| omission.reason == wit::OmissionReason::Unreadable)
    );
    let selected = service
        .select_request(
            turn,
            wit::LaterInstructionRequest {
                targets: vec![file_target("other/lib.rs")],
                prior_source_stamps: vec![
                    stamp(source_id),
                    stamp("/private/AGENTS.md".into()),
                    stamp("f".repeat(64)),
                ],
            },
        )
        .await
        .unwrap();
    let other = service.read(selected).unwrap();
    assert!(other.unavailable_sources.is_empty());
    assert!(other.model_context.unwrap().contains("Other scoped rule."));
    assert!(matches!(
        service
            .select_request(
                turn,
                wit::LaterInstructionRequest {
                    targets: vec![file_target("src/lib.rs")],
                    prior_source_stamps: vec![wit::InstructionSourceStamp {
                        source_id: "unknown".into(),
                        content_revision: wit::Revision { value: vec![1] }
                    }]
                }
            )
            .await,
        Err(wit::ContextError::InvalidTarget)
    ));
}

#[test]
fn hostile_and_unrelated_source_binding_has_no_filesystem_effect_capability() {
    let targets = vec![ApplicableTarget {
        path: "/workspace/other/lib.rs".into(),
        kind: TargetEntryKind::File,
    }];
    let stamps = [
        "/private/AGENTS.md".into(),
        source_id("/workspace/src/AGENTS.md"),
        "f".repeat(64),
    ]
    .into_iter()
    .map(|source_id| wit::InstructionSourceStamp {
        source_id,
        content_revision: wit::Revision { value: vec![7; 32] },
    })
    .collect();
    assert!(
        bind_prior_stamps(Path::new("/workspace"), &targets, stamps)
            .unwrap()
            .is_empty()
    );
}
#[tokio::test]
async fn a_budget_omission_does_not_withdraw_a_prior_source() {
    let mut service = discovery_service(
        MemoryFileSystem::new().with_file("/workspace/src/AGENTS.md", "x".repeat(1024 * 1024)),
        Some("/home/test"),
    );
    Arc::get_mut(service.active.as_mut().unwrap())
        .unwrap()
        .context_limits
        .set(
            Name::ProjectInstructionsTotalBytes,
            trogonai_harness_config::Resolved {
                limit: trogonai_harness_config::Limit::Bytes(20),
                source: trogonai_harness_config::LimitSource::CommandLine,
            },
        );
    let turn = service.open().unwrap();
    let initial = service.gather_initial(turn, request()).await.unwrap();
    service.acknowledge(initial).unwrap();
    let selected = service
        .select_request(
            turn,
            wit::LaterInstructionRequest {
                targets: vec![file_target("src/lib.rs")],
                prior_source_stamps: vec![wit::InstructionSourceStamp {
                    source_id: source_id("/workspace/src/AGENTS.md"),
                    content_revision: wit::Revision { value: vec![7; 32] },
                }],
            },
        )
        .await
        .unwrap();
    let batch = service.read(selected).unwrap();
    assert!(batch.unavailable_sources.is_empty());
    assert!(batch.included.is_empty());
    assert!(
        batch
            .model_context
            .as_deref()
            .unwrap_or("")
            .contains("action=\"omitted\"")
    );
}
#[test]
fn context_turn_capacity_is_shared_by_clones_and_recovers_after_drop() {
    let service = service();
    let turns = (0..64)
        .map(|_| service.open().expect("turn within host ceiling"))
        .collect::<Vec<_>>();
    assert!(matches!(service.clone().open(), Err(wit::ContextError::LimitExceeded)));
    assert!(service.policy(turns[1]).is_ok());
    service.drop_turn(turns[0]);
    let replacement = service.open().expect("dropped turn restores capacity");
    assert_ne!(replacement, turns[0]);
    assert!(matches!(service.policy(turns[0]), Err(wit::ContextError::Conflict)));
    assert!(matches!(service.open(), Err(wit::ContextError::LimitExceeded)));
}

#[tokio::test]
async fn context_selection_capacity_preserves_ledgers_and_recovers_after_drop() {
    let service = service();
    let first = service.open().expect("first turn");
    let second = service.open().expect("second turn");
    let mut selections = Vec::new();
    for _ in 0..256 {
        selections.push(
            service
                .gather_initial(first, request())
                .await
                .expect("selection within host ceiling"),
        );
    }
    assert!(matches!(
        service.gather_initial(second, request()).await,
        Err(wit::ContextError::LimitExceeded)
    ));
    assert_eq!(
        service.read(selections[0]).expect("retained selection").based_on.value,
        revision(0).value
    );
    assert_eq!(
        service
            .acknowledge(selections[0])
            .expect("existing selection still commits")
            .value,
        revision(1).value
    );
    service.drop_selection(selections.pop().expect("last selection"));
    let second_selection = service
        .gather_initial(second, request())
        .await
        .expect("drop restores selection capacity");
    assert_eq!(
        service
            .acknowledge(second_selection)
            .expect("independent turn ledger")
            .value,
        revision(1).value
    );
    assert!(matches!(
        service.select(first, Vec::new()).await,
        Err(wit::ContextError::LimitExceeded)
    ));
    service.drop_turn(first);
    assert!(service.select(second, Vec::new()).await.is_ok());
    assert!(matches!(service.read(selections[0]), Err(wit::ContextError::Conflict)));
    assert!(service.read(second_selection).is_ok());
}

#[tokio::test]
async fn dropping_a_turn_during_discovery_cannot_resurrect_a_selection() {
    struct PausedProvider {
        entered: tokio::sync::Notify,
        resume: tokio::sync::Notify,
    }

    #[async_trait]
    impl HostContextProvider for PausedProvider {
        async fn gather(&self, _input: &InitialContextInput<'_>) -> StructuredProviderContext {
            self.entered.notify_one();
            self.resume.notified().await;
            StructuredProviderContext::default()
        }

        async fn select(&self, _input: &LaterContextInput<'_>) -> StructuredProviderContext {
            StructuredProviderContext::default()
        }
    }

    let mut service = service();
    let provider = Arc::new(PausedProvider {
        entered: tokio::sync::Notify::new(),
        resume: tokio::sync::Notify::new(),
    });
    Arc::get_mut(service.active.as_mut().expect("active service"))
        .expect("exclusive service setup")
        .provider = provider.clone();
    let turn = service.open().expect("turn");
    let gather = service.gather_initial(turn, request());
    tokio::pin!(gather);
    tokio::select! {
        () = provider.entered.notified() => {}
        result = &mut gather => panic!("discovery must wait for its provider: {result:?}"),
    }
    service.drop_turn(turn);
    provider.resume.notify_one();
    assert!(matches!(gather.await, Err(wit::ContextError::Conflict)));
    let resources = service
        .active_service()
        .expect("active service")
        .resources
        .lock()
        .expect("resource state");
    assert!(resources.turns.is_empty());
    assert!(resources.selections.is_empty());
}

#[tokio::test]
async fn ancestor_rules_keep_distinct_labels_that_name_no_location() {
    let files = MemoryFileSystem::new()
        .with_file("/home/dev/AGENTS.md", "Home rule.\n")
        .with_file("/home/dev/work/AGENTS.md", "Work rule.\n")
        .with_directory("/home/dev/work/repo");
    let (_, host) = compare(files, "/home/dev/work/repo", Some("/home"), ContextLimits::default()).await;

    let labels = host
        .included
        .iter()
        .map(|item| item.source.label.as_str())
        .collect::<Vec<_>>();
    assert_eq!(labels, ["../../AGENTS.md", "../AGENTS.md"]);
}
