use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_agent::context_contract::{
    ContextDelivery, ContextDeliveryError, ContextOmissionInput, ContextProvider, ContextTurnId, InitialContextInput,
    Interactivity, LaterContextInput, OmissionReason, ProviderContext, StaticContextInput, TransientContextInput,
};
use trogonai_harness_agent::context_rule_report::{
    ContextRuleAction, ContextRuleOmission, ContextRuleReport, ContextRuleScope,
};
use trogonai_harness_agent::runtime_context::{
    STALE_SHELL_HANDLES_CONTEXT, append_focused_verification_context, append_workspace_access_context,
    permission_mode_context,
};
use trogonai_harness_contracts::TargetEntryKind;
use trogonai_harness_host::Clock;
use trogonai_harness_text::ModelScalar;
use trogonai_harness_types::Message;

use crate::bindings::trogonstack::trogonai_context::workspace_context as wit;

mod constants;

use constants::NONINTERACTIVE_GUIDANCE;

pub(crate) struct WitContextProvider {
    clock: Arc<dyn Clock>,
    turns: Mutex<BTreeMap<ContextTurnId, Arc<wit::InstructionTurn>>>,
    deliveries: Mutex<DeliveryResources>,
}

#[derive(Default)]
struct DeliveryResources {
    next: u64,
    selections: BTreeMap<u64, RetainedSelection>,
}

struct RetainedSelection {
    turn: ContextTurnId,
    selection: wit::InstructionSelection,
    acknowledged: bool,
}

impl std::fmt::Debug for WitContextProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("WitContextProvider").finish_non_exhaustive()
    }
}

impl WitContextProvider {
    pub(crate) fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            turns: Mutex::new(BTreeMap::new()),
            deliveries: Mutex::new(DeliveryResources::default()),
        }
    }

    async fn turn(&self, id: ContextTurnId) -> Result<Arc<wit::InstructionTurn>, ()> {
        if let Some(turn) = self.turns.lock().map_err(|_| ())?.get(&id) {
            return Ok(Arc::clone(turn));
        }
        let opened = wit::open_instructions().await.map_err(|_| ())?;
        let opened = Arc::new(opened);
        self.turns.lock().map_err(|_| ())?.insert(id, Arc::clone(&opened));
        Ok(opened)
    }

    fn retain_selection(
        &self,
        turn: ContextTurnId,
        selection: wit::InstructionSelection,
        delivered_revisions: &[trogonai_harness_types::context_note::ContextSourceStamp],
    ) -> ProviderContext {
        let Ok(mut batch) = selection.read() else {
            return unavailable_context();
        };
        let source_stamps = batch
            .included
            .iter()
            .map(|included| {
                let revision: [u8; 32] = included.content_revision.value.clone().try_into().ok()?;
                Some(trogonai_harness_types::context_note::ContextSourceStamp {
                    source: included.source.id.clone(),
                    revision: trogonai_harness_types::hash::ContentHash::from_bytes(revision),
                })
            })
            .collect::<Option<Vec<_>>>();
        let Some(mut source_stamps) = source_stamps else {
            return unavailable_context();
        };
        let unavailable_sources = batch
            .unavailable_sources
            .iter()
            .map(|stamp| {
                let revision: [u8; 32] = stamp.content_revision.value.clone().try_into().ok()?;
                Some(trogonai_harness_types::context_note::ContextSourceStamp {
                    source: stamp.source_id.clone(),
                    revision: trogonai_harness_types::hash::ContentHash::from_bytes(revision),
                })
            })
            .collect::<Option<Vec<_>>>();
        let Some(unavailable_sources) = unavailable_sources else {
            return unavailable_context();
        };
        if !source_stamps.is_empty()
            && source_stamps.iter().all(|stamp| delivered_revisions.contains(stamp))
            // Total-limit drops are recorded for telemetry only.
            && batch
                .omissions
                .iter()
                .all(|omission| omission.reason == wit::OmissionReason::TotalLimit)
        {
            batch.model_context = None;
            batch.included.clear();
            source_stamps.clear();
        }
        let mut resources = self
            .deliveries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sequence) = resources.next.checked_add(1) else {
            return unavailable_context();
        };
        resources.next = sequence;
        resources.selections.insert(
            sequence,
            RetainedSelection {
                turn,
                selection,
                acknowledged: false,
            },
        );
        let rule_reports = rule_reports(&batch, delivered_revisions);
        ProviderContext {
            unavailable_sources,
            source_stamps,
            content: batch.model_context,
            delivered_sources: batch.included.into_iter().map(|included| included.source.id).collect(),
            evaluated_endpoints: batch
                .evaluated_targets
                .into_iter()
                .map(|target| target.path.value)
                .collect(),
            notices: batch.notices,
            delivery: Some(ContextDelivery::new(turn, sequence)),
            rule_reports,
        }
    }
}

/// What became of each instruction file in `batch`, named by the host's safe
/// label, never a native path. A file the turn was already shown at this
/// revision is not reported again.
fn rule_reports(
    batch: &wit::InstructionBatch,
    delivered_revisions: &[trogonai_harness_types::context_note::ContextSourceStamp],
) -> Vec<ContextRuleReport> {
    let mut reports: Vec<ContextRuleReport> = batch
        .included
        .iter()
        .filter(|included| {
            !delivered_revisions.iter().any(|stamp| {
                stamp.source == included.source.id
                    && stamp.revision.as_bytes()[..] == included.content_revision.value[..]
            })
        })
        .map(|included| {
            let bytes = included.span.end_byte.saturating_sub(included.span.start_byte);
            let revision = trogonai_harness_types::hex::encode(&included.content_revision.value);
            let observed_bytes = batch
                .truncations
                .iter()
                .find(|cut| cut.source.id == included.source.id)
                .map(|cut| cut.observed_bytes);
            let action = ContextRuleAction::shown(bytes, revision, observed_bytes);
            ContextRuleReport {
                source: included.source.id.clone(),
                path: included.source.label.clone(),
                scope: Some(match included.scope {
                    wit::InstructionScope::Global => ContextRuleScope::Global,
                    wit::InstructionScope::Ancestor(_) => ContextRuleScope::Ancestor,
                    wit::InstructionScope::Workspace => ContextRuleScope::Workspace,
                    wit::InstructionScope::Subtree(_) => ContextRuleScope::Subtree,
                }),
                action,
            }
        })
        .collect();
    reports.extend(batch.omissions.iter().map(|omission| ContextRuleReport {
        source: omission.source.id.clone(),
        path: omission.source.label.clone(),
        scope: None,
        action: ContextRuleAction::Omitted(match omission.reason {
            wit::OmissionReason::HomeUnavailable => ContextRuleOmission::HomeUnavailable,
            wit::OmissionReason::WorkspaceOutsideHome => ContextRuleOmission::HomeOutsideWorkspace,
            wit::OmissionReason::UnsafeTarget => ContextRuleOmission::UnsafeTarget,
            wit::OmissionReason::Unreadable => ContextRuleOmission::Unreadable,
            wit::OmissionReason::Oversized => ContextRuleOmission::Oversized,
            wit::OmissionReason::NonRegular => ContextRuleOmission::NonRegular,
            wit::OmissionReason::Symlink => ContextRuleOmission::Symlink,
            wit::OmissionReason::SelectionCap => ContextRuleOmission::SelectionCap,
            wit::OmissionReason::TotalLimit => ContextRuleOmission::TotalLimit,
        }),
    }));
    reports
}

#[async_trait]
impl ContextProvider for WitContextProvider {
    fn id(&self) -> &str {
        "wasm.host_context"
    }

    async fn gather_project_context(&self, input: &InitialContextInput<'_>) -> ProviderContext {
        let Ok(turn) = self.turn(input.turn).await else {
            return unavailable_context();
        };
        let request = wit::InitialInstructionRequest {
            targets: input
                .targets
                .iter()
                .filter_map(|target| target_to_wit(input.workspace_root, target))
                .collect(),
            upstream_omissions: input.omissions.iter().map(omission_to_wit).collect(),
            upstream_omission_overflow: input.omission_summary.map(|summary| wit::OmissionSummary {
                counts: OmissionReason::ALL
                    .into_iter()
                    .filter_map(|reason| {
                        let count = summary.reason_counts[reason.index()];
                        (count > 0).then(|| wit::OmissionCount {
                            reason: omission_reason_to_wit(reason),
                            count: u64::try_from(count).unwrap_or(u64::MAX),
                        })
                    })
                    .collect(),
                digest: wit::Revision {
                    value: summary.digest.to_vec(),
                },
            }),
        };
        let Ok(selection) = turn.gather_initial(request).await else {
            return unavailable_context();
        };
        self.retain_selection(input.turn, selection, &[])
    }

    async fn select_applicable_project_context(&self, input: &LaterContextInput<'_>) -> ProviderContext {
        let Ok(turn) = self.turn(input.turn).await else {
            return unavailable_context();
        };
        let targets = input
            .targets
            .iter()
            .filter_map(|target| target_to_wit(input.workspace_root, target))
            .collect();
        let request = wit::LaterInstructionRequest {
            targets,
            prior_source_stamps: input
                .prior_revisions
                .iter()
                .chain(input.delivered_revisions)
                .map(|stamp| wit::InstructionSourceStamp {
                    source_id: stamp.source.clone(),
                    content_revision: wit::Revision {
                        value: stamp.revision.as_bytes().to_vec(),
                    },
                })
                .collect(),
        };
        let Ok(selection) = turn.select_for_targets(request).await else {
            return unavailable_context();
        };
        self.retain_selection(input.turn, selection, input.delivered_revisions)
    }

    fn append_static(&self, input: &StaticContextInput<'_>, messages: &mut Vec<Message>) {
        messages.push(Message::system(
            trogonai_harness_types::context_note::CONTEXT_NOTE_GUIDANCE,
        ));
        trogonai_harness_agent::runtime_context::append_static(input.project_context, messages);
    }

    async fn append_transient(&self, input: &TransientContextInput<'_>, messages: &mut Vec<Message>) {
        let fragment = wit::read_turn_facts().await.map_or_else(
            |_| unavailable_turn_fragment(input.workspace_root, self.clock.as_ref()),
            |facts| render_turn_facts(input.workspace_root, self.clock.as_ref(), &facts),
        );
        messages.push(Message::system(match input.interactivity {
            Interactivity::Interactive => fragment,
            Interactivity::Noninteractive => format!("{fragment}\n{NONINTERACTIVE_GUIDANCE}"),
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
                    text: STALE_SHELL_HANDLES_CONTEXT.to_owned(),
                },
            });
        }
        append_focused_verification_context(input.tracker, messages);
    }

    fn acknowledge_delivery(&self, delivery: ContextDelivery) -> Result<(), ContextDeliveryError> {
        let mut resources = self.deliveries.lock().map_err(|_| ContextDeliveryError::Failed)?;
        let retained = resources
            .selections
            .get_mut(&delivery.sequence())
            .ok_or(ContextDeliveryError::Conflict)?;
        if retained.turn != delivery.turn() {
            return Err(ContextDeliveryError::Conflict);
        }
        if retained.acknowledged {
            return Ok(());
        }
        retained.selection.acknowledge().map_err(|error| match error {
            wit::ContextError::Conflict => ContextDeliveryError::Conflict,
            _ => ContextDeliveryError::Failed,
        })?;
        retained.acknowledged = true;
        Ok(())
    }

    fn end_context_turn(&self, turn: ContextTurnId) {
        self.turns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&turn);
        self.deliveries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .selections
            .retain(|_, retained| retained.turn != turn);
    }
}

fn unavailable_context() -> ProviderContext {
    ProviderContext {
        notices: vec!["[context] host context service unavailable".to_owned()],
        ..ProviderContext::default()
    }
}

fn target_to_wit(
    workspace_root: &Path,
    target: &trogonai_harness_agent::tool_preparation::ApplicableTarget,
) -> Option<wit::InstructionTarget> {
    let path = Path::new(&target.path).strip_prefix(workspace_root).ok()?;
    Some(wit::InstructionTarget {
        path: wit::RelativePath {
            value: path.to_string_lossy().into_owned(),
        },
        kind: match target.kind {
            TargetEntryKind::File => wit::TargetKind::File,
            TargetEntryKind::Directory => wit::TargetKind::Directory,
        },
    })
}

fn omission_to_wit(omission: &ContextOmissionInput) -> wit::UpstreamOmission {
    wit::UpstreamOmission {
        source_label: omission.source.clone(),
        reason: omission_reason_to_wit(omission.reason),
    }
}

fn omission_reason_to_wit(reason: OmissionReason) -> wit::OmissionReason {
    match reason {
        OmissionReason::HomeUnavailable => wit::OmissionReason::HomeUnavailable,
        OmissionReason::HomeOutsideWorkspace => wit::OmissionReason::WorkspaceOutsideHome,
        OmissionReason::UnsafeTarget => wit::OmissionReason::UnsafeTarget,
        OmissionReason::Unreadable => wit::OmissionReason::Unreadable,
        OmissionReason::Oversized => wit::OmissionReason::Oversized,
        OmissionReason::NonRegular => wit::OmissionReason::NonRegular,
        OmissionReason::Symlink => wit::OmissionReason::Symlink,
        OmissionReason::SelectionCap => wit::OmissionReason::SelectionCap,
        OmissionReason::TotalLimit => wit::OmissionReason::TotalLimit,
    }
}

fn render_turn_facts(workspace_root: &Path, clock: &dyn Clock, facts: &wit::TurnFacts) -> String {
    let mut out = String::from("<trogonai-turn-context>\n");
    let cwd = workspace_root.join(&facts.cwd.value);
    writeln!(
        out,
        "workspace_root: {}",
        ModelScalar::encode(&workspace_root.to_string_lossy())
    )
    .unwrap();
    writeln!(
        out,
        "current_directory: {}",
        ModelScalar::encode(&cwd.to_string_lossy())
    )
    .unwrap();
    writeln!(
        out,
        "operating_system: {}",
        ModelScalar::encode(&facts.operating_system)
    )
    .unwrap();
    writeln!(
        out,
        "shell_path: {}",
        ModelScalar::encode(facts.shell.as_deref().unwrap_or("(unknown)"))
    )
    .unwrap();
    writeln!(
        out,
        "date_utc: {}",
        trogonai_harness_agent::turn_context::today_utc(clock)
    )
    .unwrap();
    match &facts.repository {
        wit::RepositoryObservation::Available(repository) => {
            if let Some(head) = &repository.head {
                let value = match head {
                    wit::RepositoryHead::Branch(value)
                    | wit::RepositoryHead::Reference(value)
                    | wit::RepositoryHead::Detached(value) => value,
                };
                writeln!(out, "git_branch: {}", ModelScalar::encode(value)).unwrap();
            }
            writeln!(
                out,
                "git_worktree: {}",
                match repository.worktree {
                    wit::WorktreeObservation::Dirty => "dirty",
                    wit::WorktreeObservation::Unknown => "unknown",
                }
            )
            .unwrap();
            if let Some(identity) = &repository.identity {
                writeln!(
                    out,
                    "github_repo: {}/{}",
                    ModelScalar::encode(&identity.owner),
                    ModelScalar::encode(&identity.name)
                )
                .unwrap();
                writeln!(out, "repo_name: {}", ModelScalar::encode(&identity.name)).unwrap();
                writeln!(out, "github_host: {}", ModelScalar::encode(&identity.host)).unwrap();
            }
        }
        wit::RepositoryObservation::NotApplicable => out.push_str("git_available: false\ngit_worktree: unavailable\n"),
        wit::RepositoryObservation::Unavailable => {
            out.push_str("git_available: unavailable\ngit_worktree: unavailable\n")
        }
    }
    out.push_str("</trogonai-turn-context>");
    out
}

fn unavailable_turn_fragment(workspace_root: &Path, clock: &dyn Clock) -> String {
    format!(
        "<trogonai-turn-context>\nworkspace_root: {}\ncurrent_directory: (unavailable)\noperating_system: unavailable\nshell_path: (unknown)\ndate_utc: {}\ngit_available: unavailable\ngit_worktree: unavailable\n</trogonai-turn-context>",
        ModelScalar::encode(&workspace_root.to_string_lossy()),
        trogonai_harness_agent::turn_context::today_utc(clock),
    )
}

#[cfg(test)]
#[path = "context_adapter_tests.rs"]
mod tests;
