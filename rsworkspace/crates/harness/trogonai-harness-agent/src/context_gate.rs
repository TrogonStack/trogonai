//! The gate a tool call passes on its way to being run.

use trogonai_harness_types::Message;

use crate::context_contract::{ContextScope, DeliveryState, ProviderContext, Registry};
use crate::tool_preparation::{Candidate, CandidateKind, Preparation};

/// Puts what a provider just settled in front of the model.
pub fn commit_selected_context(
    stable_prefix: &mut Vec<Message>,
    delivery_state: &mut DeliveryState,
    selected: &mut ProviderContext,
) {
    let _ = stable_prefix;
    let sources = selected.source_stamps.clone();
    delivery_state.commit(selected);
    if !selected.unavailable_sources.is_empty() {
        delivery_state.pending_notes.push(trogonai_harness_types::context_note::ContextNote {
            kind: trogonai_harness_types::context_note::ContextNoteKind::ScopedRulesUnavailable,
            sources: std::mem::take(&mut selected.unavailable_sources),
            text: "These previously admitted project instructions are no longer available. Stop applying their prior bodies.".into(),
        });
    }
    if let Some(mut text) = selected.content.take() {
        let reminder = !sources.is_empty()
            && sources
                .iter()
                .all(|source| delivery_state.prior_revisions.contains(source));
        let kind = if reminder {
            text = "Previously delivered project instructions still apply to the stated sources.".into();
            trogonai_harness_types::context_note::ContextNoteKind::ScopedRuleReminder
        } else {
            trogonai_harness_types::context_note::ContextNoteKind::ScopedRules
        };
        delivery_state
            .pending_notes
            .push(trogonai_harness_types::context_note::ContextNote { kind, sources, text });
    }
}

/// What the step knows about one call when it decides whether to defer it.
#[derive(Debug, Clone, Copy)]
pub struct DeferralQuestion<'a> {
    /// What the call turned out to be, when it was classified at all.
    pub preparation: Option<&'a Preparation>,
    /// Whether the call only reads.
    pub read_only: bool,
    /// Whether it is the only call in the step.
    pub only_call: bool,
}

/// Whether a call waits for context the step just settled, before it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextDeferral {
    /// The call runs as it stands.
    Runs,
    /// The call waits, so the model reads the rules before it acts on them.
    Waits,
    /// Whether it waits depends on what the registry says about its entries.
    AsksTheRegistry,
}

impl ContextDeferral {
    /// What a call does about a context selection the step has just made.
    ///
    /// A call that only reads never waits, because nothing it does can be the
    /// thing a rule was about. A step carrying one call does not ask the
    /// registry anything: the selection was made for that call, so being a
    /// candidate at all is the whole answer. A step carrying several has to ask
    /// per call, because the selection was made for the batch and may say
    /// nothing about any given member of it.
    #[must_use]
    pub const fn of(question: DeferralQuestion<'_>) -> Self {
        if question.read_only {
            return Self::Runs;
        }
        match question.preparation {
            None | Some(Preparation::Terminal(_)) => Self::Runs,
            Some(Preparation::Candidate(_)) => {
                if question.only_call {
                    Self::Waits
                } else {
                    Self::AsksTheRegistry
                }
            }
        }
    }
}

/// Whether a call is about something the model has not been told the rules for.
///
/// A call whose entries could not be settled is admitted through the gate
/// rather than answered here: what it is about is not known, so the only safe
/// answer is that it might be about something new.
pub async fn candidate_has_applicable_context_delta(
    registry: &Registry,
    scope: ContextScope<'_>,
    delivery_state: &DeliveryState,
    candidate: &Candidate,
) -> bool {
    match candidate.kind {
        CandidateKind::AdvertisedDynamic | CandidateKind::DeferredDynamic | CandidateKind::LegacyTargetResolution => {
            return true;
        }
        CandidateKind::Registered => {
            if candidate.applicable_targets.is_empty() {
                return false;
            }
        }
    }

    let selected = registry
        .select_default_applicable_context(&scope.later_input(&candidate.applicable_targets, delivery_state))
        .await;
    selected.content.is_some() || !selected.unavailable_sources.is_empty()
}

#[cfg(test)]
mod tests;
