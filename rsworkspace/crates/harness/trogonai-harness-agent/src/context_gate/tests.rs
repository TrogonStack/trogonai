use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;

use trogonai_harness_config::Limits as ContextLimits;
use trogonai_harness_contracts::TargetEntryKind;

use super::*;
use crate::context_contract::{ContextProvider, LaterContextInput, StaticContextInput, TransientContextInput};
use crate::tool_preparation::{ApplicableTarget, Terminal, TerminalKind, ToolStatus};

#[derive(Debug)]
struct RulesFor {
    source: String,
}

#[async_trait]
impl ContextProvider for RulesFor {
    fn id(&self) -> &str {
        "rules"
    }

    async fn gather_project_context(
        &self,
        _input: &crate::context_contract::InitialContextInput<'_>,
    ) -> ProviderContext {
        ProviderContext::default()
    }

    async fn select_applicable_project_context(&self, input: &LaterContextInput<'_>) -> ProviderContext {
        let already = input
            .delivered_sources
            .iter()
            .any(|delivered| delivered == &self.source);
        if already || input.targets.is_empty() {
            return ProviderContext::default();
        }
        ProviderContext {
            rule_reports: Vec::new(),
            unavailable_sources: Vec::new(),
            source_stamps: Vec::new(),
            content: Some("the rules for src".to_owned()),
            delivered_sources: vec![self.source.clone()],
            evaluated_endpoints: vec!["/repo/src".to_owned()],
            notices: Vec::new(),
            delivery: None,
        }
    }

    fn append_static(&self, _input: &StaticContextInput<'_>, _messages: &mut Vec<Message>) {}

    async fn append_transient(&self, _input: &TransientContextInput<'_>, _messages: &mut Vec<Message>) {}
}

fn registry() -> Registry {
    Registry::new(Arc::new(RulesFor {
        source: "src/AGENTS.md".to_owned(),
    }))
}

fn scope(limits: &ContextLimits) -> ContextScope<'_> {
    ContextScope {
        turn: crate::context_contract::ContextTurnId::scoped("context-gate-test", 1),
        workspace_root: Path::new("/repo"),
        access_scope: None,
        context_limits: limits,
    }
}

fn candidate(kind: CandidateKind, targets: Vec<ApplicableTarget>) -> Candidate {
    Candidate {
        kind,
        applicable_targets: targets,
    }
}

fn src_target() -> ApplicableTarget {
    ApplicableTarget {
        path: "src/main.rs".to_owned(),
        kind: TargetEntryKind::File,
    }
}

#[test]
fn committing_retains_content_outside_initial_instructions() {
    let mut stable_prefix = vec![Message::system("the system prompt".to_owned())];
    let mut state = DeliveryState::default();
    let mut selected = ProviderContext {
        rule_reports: Vec::new(),
        unavailable_sources: Vec::new(),
        source_stamps: Vec::new(),
        content: Some("the rules for src".to_owned()),
        delivered_sources: vec!["src/AGENTS.md".to_owned()],
        evaluated_endpoints: vec!["/repo/src".to_owned()],
        notices: Vec::new(),
        delivery: None,
    };

    commit_selected_context(&mut stable_prefix, &mut state, &mut selected);

    assert_eq!(stable_prefix.len(), 1);
    assert_eq!(state.pending_notes[0].text, "the rules for src");
    assert_eq!(state.delivered_sources, vec!["src/AGENTS.md".to_owned()]);
    assert!(selected.content.is_none());
}

#[test]
fn committing_nothing_adds_no_message() {
    let mut stable_prefix = Vec::new();
    let mut state = DeliveryState::default();
    let mut selected = ProviderContext {
        rule_reports: Vec::new(),
        unavailable_sources: Vec::new(),
        source_stamps: Vec::new(),
        content: None,
        delivered_sources: Vec::new(),
        evaluated_endpoints: vec!["/repo/src".to_owned()],
        notices: Vec::new(),
        delivery: None,
    };

    commit_selected_context(&mut stable_prefix, &mut state, &mut selected);

    assert!(stable_prefix.is_empty());
    assert_eq!(state.evaluated_endpoints, vec!["/repo/src".to_owned()]);
}

#[test]
fn committing_the_same_selection_twice_delivers_it_once() {
    let mut stable_prefix = Vec::new();
    let mut state = DeliveryState::default();
    let mut selected = ProviderContext {
        rule_reports: Vec::new(),
        unavailable_sources: Vec::new(),
        source_stamps: Vec::new(),
        content: Some("the rules for src".to_owned()),
        delivered_sources: vec!["src/AGENTS.md".to_owned()],
        evaluated_endpoints: Vec::new(),
        notices: Vec::new(),
        delivery: None,
    };

    commit_selected_context(&mut stable_prefix, &mut state, &mut selected);
    commit_selected_context(&mut stable_prefix, &mut state, &mut selected);

    assert!(stable_prefix.is_empty());
    assert_eq!(state.pending_notes.len(), 1);
    assert_eq!(state.delivered_sources.len(), 1);
}

#[test]
fn a_call_about_a_new_file_has_a_delta() {
    let limits = ContextLimits::default();
    let asked = candidate(CandidateKind::Registered, vec![src_target()]);

    assert!(block_on(candidate_has_applicable_context_delta(
        &registry(),
        scope(&limits),
        &DeliveryState::default(),
        &asked,
    )));
}

#[test]
fn a_call_about_a_file_already_covered_has_none() {
    let limits = ContextLimits::default();
    let asked = candidate(CandidateKind::Registered, vec![src_target()]);
    let state = DeliveryState {
        pending_notes: Vec::new(),
        delivered_revisions: Vec::new(),
        prior_revisions: Vec::new(),
        delivered_sources: vec!["src/AGENTS.md".to_owned()],
        evaluated_endpoints: Vec::new(),
    };

    assert!(!block_on(candidate_has_applicable_context_delta(
        &registry(),
        scope(&limits),
        &state,
        &asked,
    )));
}

#[test]
fn a_registered_call_about_nothing_is_not_asked() {
    let limits = ContextLimits::default();
    let asked = candidate(CandidateKind::Registered, Vec::new());

    assert!(!block_on(candidate_has_applicable_context_delta(
        &registry(),
        scope(&limits),
        &DeliveryState::default(),
        &asked,
    )));
}

#[test]
fn a_call_whose_entries_are_unsettled_is_admitted() {
    let limits = ContextLimits::default();
    for kind in [
        CandidateKind::AdvertisedDynamic,
        CandidateKind::DeferredDynamic,
        CandidateKind::LegacyTargetResolution,
    ] {
        assert!(
            block_on(candidate_has_applicable_context_delta(
                &registry(),
                scope(&limits),
                &DeliveryState::default(),
                &candidate(kind, Vec::new()),
            )),
            "{kind:?} was not admitted"
        );
    }
}

fn asking(preparation: Option<&Preparation>, read_only: bool, only_call: bool) -> ContextDeferral {
    ContextDeferral::of(DeferralQuestion {
        preparation,
        read_only,
        only_call,
    })
}

fn a_candidate() -> Preparation {
    Preparation::Candidate(candidate(CandidateKind::Registered, vec![src_target()]))
}

fn already_over() -> Preparation {
    Preparation::Terminal(Terminal {
        kind: TerminalKind::IdempotentSkip,
        model_output: None,
        status: ToolStatus::Success,
    })
}

#[test]
fn a_call_that_only_reads_never_waits_for_rules() {
    assert_eq!(asking(Some(&a_candidate()), true, true), ContextDeferral::Runs);
    assert_eq!(asking(Some(&a_candidate()), true, false), ContextDeferral::Runs);
}

#[test]
fn a_call_that_is_already_over_never_waits() {
    assert_eq!(asking(Some(&already_over()), false, true), ContextDeferral::Runs);
    assert_eq!(asking(Some(&already_over()), false, false), ContextDeferral::Runs);
}

#[test]
fn a_call_nothing_classified_never_waits() {
    assert_eq!(asking(None, false, true), ContextDeferral::Runs);
    assert_eq!(asking(None, false, false), ContextDeferral::Runs);
}

#[test]
fn a_step_of_one_call_knows_the_selection_was_made_for_it() {
    assert_eq!(asking(Some(&a_candidate()), false, true), ContextDeferral::Waits);
}

#[test]
fn a_step_of_several_calls_asks_about_each_of_them() {
    assert_eq!(
        asking(Some(&a_candidate()), false, false),
        ContextDeferral::AsksTheRegistry
    );
}
