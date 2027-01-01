use anyhow::{Context, Result};
use board_domain::{
    issue_book::{TransferDecision, TransferId},
    transfer_process::RecordTransferProgress,
};
use buffa::Message;
use sha2::{Digest, Sha256};
use trogonai_board_issues_proto::v1::{
    TransferEffectConfirmed, TransferProcessDecision, TransferProcessEvent, TransferStep,
};

use crate::{Store, issues::proto::transfer_decision_to_proto};

pub(super) struct Effects {
    id: TransferId,
    source: String,
    plan: TransferProcessDecision,
}

impl Effects {
    pub(super) fn new(id: TransferId, source: &str, decision: &TransferDecision) -> Self {
        Self {
            id,
            source: source.into(),
            plan: TransferProcessDecision {
                decision: transfer_decision_to_proto(decision).into(),
                ..Default::default()
            },
        }
    }

    pub(super) fn push(&mut self, step: TransferStep, board: &str, subject: String, input: &[u8]) {
        let mut effect = TransferEffectConfirmed {
            step,
            board: board.into(),
            subject,
            input_digest: Vec::new(),
        };
        let mut digest = Sha256::new();
        for value in [
            self.plan.decision.encode_to_vec(),
            effect.encode_to_vec(),
            input.to_vec(),
        ] {
            digest.update((value.len() as u64).to_be_bytes());
            digest.update(value);
        }
        effect.input_digest = digest.finalize().to_vec();
        self.plan.required_effects.push(effect);
    }

    pub(super) fn for_decision(decision: &TransferDecision) -> Self {
        let (source, destination, id) = match decision {
            TransferDecision::Accepted(arrival) => {
                let receipt = &arrival.transfer.receipt;
                (&receipt.source.board, &receipt.destination.board, &receipt.source.id)
            }
            TransferDecision::Rejected(rejection) => {
                let identity = &rejection.identity;
                (&identity.source.board, &identity.destination_board, &identity.source.id)
            }
        };
        let mut effects = Self::new(decision.id(), source, decision);
        let mut add = |step, board: &str, suffix: String| {
            effects.push(step, board, format!("trogonai.board.v1.events.{board}.{suffix}"), &[]);
        };
        match decision {
            TransferDecision::Accepted(arrival) => {
                add(
                    TransferStep::ContentActivated,
                    destination,
                    format!("transfer_content.{id}"),
                );
                let home = &arrival.transfer.home;
                for replica in [home, source, destination] {
                    let subject = format!("trogonai.board.v1.events.{home}.issue_owner.{id}");
                    if !effects
                        .plan
                        .required_effects
                        .iter()
                        .any(|e| &e.board == replica && e.subject == subject)
                    {
                        effects.push(TransferStep::OwnerRecorded, replica, subject, &[]);
                    }
                }
                for board in [source, destination] {
                    effects.push(
                        TransferStep::HomeRecorded,
                        board,
                        format!("trogonai.board.v1.events.{board}.issue_home.{id}"),
                        &[],
                    );
                }
                for board in [source, destination] {
                    effects.push(
                        TransferStep::RelationshipsRelocated,
                        board,
                        format!("trogonai.board.v1.events.{board}.issue_relationships.relationships"),
                        &[],
                    );
                }
                effects.push(
                    TransferStep::SourceDeparted,
                    source,
                    format!("trogonai.board.v1.events.{source}.issue.issues"),
                    &[],
                );
                effects.push(
                    TransferStep::SourceRetired,
                    source,
                    format!("trogonai.board.v1.events.{source}.transfer_content.{id}"),
                    &[],
                );
            }
            TransferDecision::Rejected(_) => {
                add(TransferStep::SourceRejected, source, "issue.issues".into());
                add(TransferStep::SourceUnlocked, source, "issue.issues".into());
                add(
                    TransferStep::ContentDiscarded,
                    destination,
                    format!("transfer_content.{id}"),
                );
            }
        }
        effects
    }

    pub(super) async fn done(&self, store: &Store, step: TransferStep) -> Result<bool> {
        let state = Box::pin(store.transfer_process_state(&self.source, &self.id)).await?;
        Ok(self
            .plan
            .required_effects
            .iter()
            .enumerate()
            .filter(|(_, e)| e.step == step)
            .all(|(index, _)| index < state.confirmed_count()))
    }
    pub(super) async fn begin(store: &Store, decision: &TransferDecision) -> Result<Self> {
        let mut effects = Self::for_decision(decision);
        if let Some(existing) = Box::pin(store.transfer_process_state(&effects.source, &effects.id))
            .await?
            .plan()
        {
            anyhow::ensure!(
                existing.decision == effects.plan.decision,
                "conflicting transfer decision"
            );
            effects.plan = existing.clone();
        } else {
            Box::pin(effects.record(store)).await?;
        }
        Ok(effects)
    }

    pub(super) async fn confirm_step(&self, store: &Store, step: TransferStep) -> Result<()> {
        for effect in self.plan.required_effects.iter().filter(|e| e.step == step) {
            Box::pin(self.confirm(store, step, &effect.board, &effect.subject)).await?;
        }
        Ok(())
    }

    pub(super) async fn record(&self, store: &Store) -> Result<()> {
        Box::pin(self.write(
            store,
            TransferProcessEvent {
                event: Some(self.plan.clone().into()),
            },
        ))
        .await
    }

    pub(super) async fn confirm(&self, store: &Store, step: TransferStep, board: &str, subject: &str) -> Result<()> {
        let effect = self
            .plan
            .required_effects
            .iter()
            .find(|e| e.step == step && e.board == board && e.subject == subject)
            .context("transfer effect outside plan")?;
        Box::pin(self.write(
            store,
            TransferProcessEvent {
                event: Some(
                    trogonai_board_issues_proto::v1::transfer_process_event::Event::Confirmed(Box::new(effect.clone())),
                ),
            },
        ))
        .await
    }

    pub(super) async fn finish(&self, store: &Store) -> Result<()> {
        Box::pin(self.write(
            store,
            TransferProcessEvent {
                event: Some((*self.plan.decision).clone().into()),
            },
        ))
        .await
    }
    async fn write(&self, store: &Store, event: TransferProcessEvent) -> Result<()> {
        Box::pin(store.record_transfer_progress(
            &self.source,
            &RecordTransferProgress {
                id: self.id.clone(),
                event,
            },
        ))
        .await?;
        Ok(())
    }
}
