//! The processors: they poll the projection for work and finish it.
//!
//! Each step re-reads the streams it depends on and is safe to repeat: a step
//! that finds its work already done, or refused as a stale repeat, is a
//! success, so a redelivery or a second tick changes nothing.

use std::sync::Arc;

use trogon_agent_vault_domain::attempt::{
    CardCharge, ClaimVaultUseAttempt, CompleteContactFill, CompleteEnvironmentSecretBind, CompleteLoginSignIn,
    CompletePaymentCardCharge, EnvironmentBinding, UseOutcome,
};
use trogon_agent_vault_domain::domain::{
    AttemptId, CardEffect, CardRejectionReason, IdempotencyKey, ItemId, ItemKind, ProcessorTokenRef, ProfileId,
    SecretRef, SecretVersion, SecretWriteFailure, UseFailureReason, UseKind, VariableName, Website,
};
use trogon_agent_vault_domain::item::{
    CardVerification, CompleteCardReplacement, DestroyVaultItem, ItemState, RecordPaymentCardVerification,
    ReplacementTokenization, ReplacementVerification, SecretWrite, StoreVaultItemSecret, Tokenization,
    TokenizePaymentCard, TokenizeReplacementCard, VerifyReplacementCard,
};
use trogon_agent_vault_domain::read_models::ItemWork;
use trogon_decider_runtime::CommandPrincipal;

use crate::claims::ClaimStep;
use crate::constants::ADMISSION_GRACE;
use crate::error::ServiceError;
use crate::plaintext::CaptureHandle;
use crate::ports::{
    CardCaptureProcessor, CardCheck, PaymentProcessor, PortError, SandboxBindingProcessor, TrustedFillProcessor,
};
use crate::service::{AgentVaultService, port_error};
use crate::store::{self, VaultStore};

/// The processors a run uses.
#[derive(Clone)]
pub struct Processors {
    pub card_capture: Arc<dyn CardCaptureProcessor>,
    pub payments: Arc<dyn PaymentProcessor>,
    pub trusted_fill: Arc<dyn TrustedFillProcessor>,
    pub sandbox: Arc<dyn SandboxBindingProcessor>,
}

/// What one pass did, for tests and logs.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PassReport {
    pub items: usize,
    pub attempts: usize,
    pub swept: usize,
}

enum Verdict {
    Done,
    Retry,
}

macro_rules! complete_attempt {
    ($service:expr, $attempt_id:expr, $principal:expr, $vault:expr, $agent_id:expr, $command:ident, $outcome:expr) => {{
        let command = $command {
            attempt_id: $attempt_id.clone(),
            outcome: $outcome,
        };
        let result = store::run(&$service.0.store, &command, $principal, None).await?;
        let events = result.events.into_vec();
        $service.fold(|p, at| p.apply_attempts($vault, $agent_id, &events, at))
    }};
}

impl<S: VaultStore> AgentVaultService<S> {
    /// One pass over every queue: items, attempts, then the sweep.
    pub async fn run_processors_once(&self, processors: &Processors) -> PassReport {
        PassReport {
            items: self.process_items(processors).await,
            attempts: self.process_attempts(processors).await,
            swept: self.sweep().await,
        }
    }

    fn log(step: &str, id: &str, result: Result<(), ServiceError>) -> bool {
        match result {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(step, id, %error, "processor step did not finish; it will be retried");
                false
            }
        }
    }

    /// Card tokenization and verification, activation, and destruction.
    pub async fn process_items(&self, processors: &Processors) -> usize {
        if let Err(error) = self.refresh().await {
            tracing::warn!(%error, "could not catch up with the events stream");
            return 0;
        }
        let work = self.projection().todo().item_work();
        let mut done = 0;
        for (raw_id, step) in work {
            let Ok(item_id) = ItemId::parse(&raw_id) else { continue };
            let result = match step {
                ItemWork::Tokenize => self.tokenize(&item_id, processors).await,
                ItemWork::VerifyCard => self.verify_card(&item_id, processors).await,
                ItemWork::Activate => self.activate(&item_id).await,
                ItemWork::CompleteDestruction => self.complete_destruction(&item_id, processors).await,
                ItemWork::ReplaceTokenize => self.replace_tokenize(&item_id, processors).await,
                ItemWork::ReplaceVerify => self.replace_verify(&item_id, processors).await,
                ItemWork::ReplaceForget => self.replace_forget(&item_id, processors).await,
                ItemWork::StoreSecret => Ok(()),
            };
            if Self::log("item", &raw_id, result) {
                done += 1;
            }
        }
        done
    }

    async fn tokenize(&self, item_id: &ItemId, processors: &Processors) -> Result<(), ServiceError> {
        let item = self.item_state(item_id).await?;
        if item.card_stage().is_some()
            || item.lifecycle() != Some(trogon_agent_vault_domain::item::ItemLifecycle::Reserved)
        {
            return Ok(());
        }
        let service = self.service_principal()?;
        let capture = item.capture_ref().and_then(|raw| CaptureHandle::parse(raw.as_str()));
        let tokenization = match capture {
            None => Tokenization::ProcessorUnavailable,
            Some(handle) => {
                if !self.claim_effect(item_id, CardEffect::Tokenize).await? {
                    return Ok(());
                }
                let key = IdempotencyKey::for_card_effect(item_id, CardEffect::Tokenize);
                match processors.card_capture.tokenize(&handle, &key).await {
                    Ok(card) => Tokenization::Tokenized {
                        token_ref: card.token_ref,
                        last_four: card.last_four,
                        expiry: card.expiry,
                    },
                    Err(_) => Tokenization::ProcessorUnavailable,
                }
            }
        };
        self.run_item(
            &TokenizePaymentCard {
                item_id: item_id.clone(),
                tokenization,
            },
            &service,
        )
        .await?;
        Ok(())
    }

    /// Tokenizes the replacement capture. A processor that refuses the capture
    /// ends the replacement with the card in use untouched; one that cannot be
    /// reached is retried on the next tick under the same claim and key.
    async fn replace_tokenize(&self, item_id: &ItemId, processors: &Processors) -> Result<(), ServiceError> {
        let item = self.item_state(item_id).await?;
        let Some(capture) = item.replacement_capture_ref() else {
            return Ok(());
        };
        let tokenization = match CaptureHandle::parse(capture.as_str()) {
            None => ReplacementTokenization::Refused,
            Some(handle) => {
                if !self.claim_effect(item_id, CardEffect::ReplaceTokenize).await? {
                    return Ok(());
                }
                let key = IdempotencyKey::for_card_replacement(
                    item_id,
                    CardEffect::ReplaceTokenize,
                    item.replacement_number(),
                );
                match processors.card_capture.tokenize(&handle, &key).await {
                    Ok(card) => ReplacementTokenization::Tokenized {
                        token_ref: card.token_ref,
                        last_four: card.last_four,
                        expiry: card.expiry,
                    },
                    Err(PortError::Rejected(_)) => ReplacementTokenization::Refused,
                    Err(error) => return Err(port_error(error)),
                }
            }
        };
        let service = self.service_principal()?;
        self.run_item(
            &TokenizeReplacementCard {
                item_id: item_id.clone(),
                tokenization,
            },
            &service,
        )
        .await?;
        Ok(())
    }

    /// Asks the processor to approve the replacement card for later charges
    /// before it takes over. An approval switches the card in use; a decline
    /// ends the replacement with the card in use untouched. A processor that
    /// cannot be reached is retried on the next tick under the same claim and
    /// key.
    async fn replace_verify(&self, item_id: &ItemId, processors: &Processors) -> Result<(), ServiceError> {
        let item = self.item_state(item_id).await?;
        let Some(token) = item.replacement_token_ref() else {
            return Ok(());
        };
        if !self.claim_effect(item_id, CardEffect::ReplaceVerify).await? {
            return Ok(());
        }
        let key = IdempotencyKey::for_card_replacement(item_id, CardEffect::ReplaceVerify, item.replacement_number());
        let verification = match processors.payments.verify(&token, &key).await {
            Ok(CardCheck::Verified) => ReplacementVerification::Approved,
            Ok(CardCheck::Rejected(reason)) => ReplacementVerification::Rejected(reason),
            Err(PortError::Rejected(_)) => ReplacementVerification::Rejected(CardRejectionReason::Declined),
            Err(error) => return Err(port_error(error)),
        };
        let service = self.service_principal()?;
        self.run_item(
            &VerifyReplacementCard {
                item_id: item_id.clone(),
                verification,
            },
            &service,
        )
        .await?;
        Ok(())
    }

    /// Forgets the token a replacement displaced, then finishes the replacement.
    async fn replace_forget(&self, item_id: &ItemId, processors: &Processors) -> Result<(), ServiceError> {
        let item = self.item_state(item_id).await?;
        let Some(token) = item.replaced_token_ref() else {
            return Ok(());
        };
        if !self.claim_effect(item_id, CardEffect::ReplaceForget).await? {
            return Ok(());
        }
        let key = IdempotencyKey::for_card_replacement(item_id, CardEffect::ReplaceForget, item.replacement_number());
        processors.payments.forget(&token, &key).await.map_err(port_error)?;
        let service = self.service_principal()?;
        self.run_item(
            &CompleteCardReplacement {
                item_id: item_id.clone(),
            },
            &service,
        )
        .await?;
        Ok(())
    }

    async fn verify_card(&self, item_id: &ItemId, processors: &Processors) -> Result<(), ServiceError> {
        let item = self.item_state(item_id).await?;
        let Some(token) = item
            .processor_token_ref
            .as_deref()
            .and_then(|raw| ProcessorTokenRef::parse(raw).ok())
        else {
            return Ok(());
        };
        if !self.claim_effect(item_id, CardEffect::Verify).await? {
            return Ok(());
        }
        let key = IdempotencyKey::for_card_effect(item_id, CardEffect::Verify);
        let verification = match processors.payments.verify(&token, &key).await {
            Ok(CardCheck::Verified) => CardVerification::Verified,
            Ok(CardCheck::Rejected(reason)) => CardVerification::Rejected(reason),
            Err(error) => return Err(port_error(error)),
        };
        let service = self.service_principal()?;
        self.run_item(
            &RecordPaymentCardVerification {
                item_id: item_id.clone(),
                token_ref: token,
                verification,
            },
            &service,
        )
        .await
    }

    async fn complete_destruction(&self, item_id: &ItemId, processors: &Processors) -> Result<(), ServiceError> {
        let item = self.item_state(item_id).await?;
        let Some(vault_id) = item.vault_id() else { return Ok(()) };
        self.finish_destruction(&vault_id, item_id, Some(processors.payments.as_ref()))
            .await
    }

    /// Started attempts: re-read the grant and the item, then use or fail.
    pub async fn process_attempts(&self, processors: &Processors) -> usize {
        if let Err(error) = self.refresh().await {
            tracing::warn!(%error, "could not catch up with the events stream");
            return 0;
        }
        let work = self.projection().todo().attempt_work();
        let mut done = 0;
        for (raw_attempt, _item, _use_kind) in work {
            let Ok(attempt_id) = AttemptId::parse(&raw_attempt) else {
                continue;
            };
            match self.process_attempt(&attempt_id, processors).await {
                Ok(Verdict::Done) => done += 1,
                Ok(Verdict::Retry) => {}
                Err(error) => tracing::warn!(attempt_id = %attempt_id, %error, "use attempt not finished"),
            }
        }
        done
    }

    async fn process_attempt(&self, attempt_id: &AttemptId, processors: &Processors) -> Result<Verdict, ServiceError> {
        let attempt = self.attempt_state(attempt_id).await?;
        if attempt.status() != Some(trogon_agent_vault_domain::attempt::AttemptStatus::Started) {
            return Ok(Verdict::Done);
        }
        let (Some(item_id), Some(grant_id), Some(use_kind), Some(agent)) = (
            attempt.item_id(),
            attempt.grant_id(),
            attempt.use_kind(),
            attempt.agent_id(),
        ) else {
            return Err(ServiceError::Internal("attempt state is incomplete".into()));
        };
        let item = self.item_state(&item_id).await?;
        let vault_id = item.vault_id();
        let service = self.service_principal()?;
        let claim_key = format!("attempt:{attempt_id}");
        // Before any claim the grant and the item are judged. Once a call is
        // claimed it is finished, never re-judged: the provider may already
        // have acted on it.
        let verdict = if attempt.claim_number() == 0 {
            let grant = self.grant_state(&grant_id).await?;
            if !item.is_active() {
                Some(Outcome::Failed(UseFailureReason::ItemUnavailable))
            } else if !grant.is_live() {
                Some(Outcome::Failed(UseFailureReason::GrantRevoked))
            } else {
                None
            }
        } else {
            None
        };
        let outcome = match verdict {
            Some(outcome) => outcome,
            None => {
                let holder = attempt.dispatch_id();
                let seen = match self.claim_step(&claim_key, attempt.claim_number(), holder.as_ref()) {
                    ClaimStep::Mine => None,
                    ClaimStep::Wait => return Ok(Verdict::Retry),
                    ClaimStep::Claim { seen } => Some(seen),
                };
                if let Some(claims_seen) = seen {
                    let claim = ClaimVaultUseAttempt {
                        attempt_id: attempt_id.clone(),
                        dispatch_id: self.claim_instance(),
                        claims_seen,
                    };
                    let won = store::run(&self.0.store, &claim, &service, None).await;
                    match won {
                        // The work queue does not depend on claims, so nothing is folded.
                        Ok(_) => {}
                        Err(error) if error.is_refusal("ATTEMPT_CLAIM_MOVED") => return Ok(Verdict::Retry),
                        Err(error) if error.is_refusal("ATTEMPT_ALREADY_COMPLETED") => return Ok(Verdict::Done),
                        Err(error) => return Err(error),
                    }
                }
                match self.perform(&item, use_kind, &attempt, processors).await {
                    Ok(outcome) => outcome,
                    Err(PortError::Unavailable(_)) => return Ok(Verdict::Retry),
                    Err(PortError::Rejected(_)) => Outcome::Failed(UseFailureReason::ProcessorUnavailable),
                }
            }
        };
        let result = self
            .complete(
                attempt_id,
                &outcome,
                &service,
                vault_id.as_ref().map(|v| v.as_str()),
                agent.as_str(),
            )
            .await;
        self.claim_settled(&claim_key);
        match result {
            Err(error) if error.is_refusal("ATTEMPT_ALREADY_COMPLETED") => Ok(Verdict::Done),
            Err(error) => Err(error),
            Ok(()) => Ok(Verdict::Done),
        }
    }

    /// Calls the processor for the use kind. A port that is down is a retry.
    async fn perform(
        &self,
        item: &ItemState,
        use_kind: UseKind,
        attempt: &trogon_agent_vault_domain::attempt::AttemptState,
        processors: &Processors,
    ) -> Result<Outcome, PortError> {
        let profile = async {
            let id = item
                .profile_id
                .as_option()
                .and_then(|id| ProfileId::try_from(id).ok())
                .ok_or_else(|| PortError::Rejected("item has no profile".into()))?;
            self.ports().profiles.get(&id).await
        };
        let key = IdempotencyKey::for_attempt(&attempt_id_of(attempt)?);
        let secret_ref = || item.secret_ref.as_deref().and_then(|raw| SecretRef::parse(raw).ok());
        Ok(match use_kind {
            UseKind::LoginSignIn => {
                let (Some(profile), Some(secret_ref)) = (profile.await?, secret_ref()) else {
                    return Ok(Outcome::Failed(UseFailureReason::SecretUnavailable));
                };
                let Some(website) = item.websites.first().and_then(|raw| Website::parse(raw.clone()).ok()) else {
                    return Ok(Outcome::Failed(UseFailureReason::ItemUnavailable));
                };
                let (Some(session), Some(version)) = (
                    attempt.session_id(),
                    item.secret_version.and_then(|v| SecretVersion::new(v).ok()),
                ) else {
                    return Ok(Outcome::Failed(UseFailureReason::FillIncomplete));
                };
                match processors
                    .trusted_fill
                    .sign_in(
                        &secret_ref,
                        version,
                        &profile,
                        &website,
                        &session,
                        &key,
                        attempt.origin().as_ref(),
                    )
                    .await
                {
                    Ok(()) => Outcome::LoginSignedIn(website),
                    Err(reason) => Outcome::Failed(reason),
                }
            }
            UseKind::ContactFill => {
                let Some(profile) = profile.await? else {
                    return Ok(Outcome::Failed(UseFailureReason::ItemUnavailable));
                };
                let Some(session) = attempt.session_id() else {
                    return Ok(Outcome::Failed(UseFailureReason::FillIncomplete));
                };
                // The use request names the origin; the decider refuses a
                // contact use without one, so an attempt without one predates
                // the field and cannot be filled.
                let Some(origin) = attempt.origin() else {
                    return Ok(Outcome::Failed(UseFailureReason::FillIncomplete));
                };
                match processors
                    .trusted_fill
                    .fill_contact(&profile, &origin, attempt.submit(), &session, &key)
                    .await
                {
                    Ok(()) => Outcome::ContactFilled,
                    Err(reason) => Outcome::Failed(reason),
                }
            }
            UseKind::EnvironmentBind => {
                let (Some(secret_ref), Some(version), Some(name), Some(session)) = (
                    secret_ref(),
                    item.secret_version.and_then(|v| SecretVersion::new(v).ok()),
                    item.variable_name
                        .as_deref()
                        .and_then(|raw| VariableName::parse(raw).ok()),
                    attempt.session_id(),
                ) else {
                    return Ok(Outcome::Failed(UseFailureReason::SecretUnavailable));
                };
                match processors
                    .sandbox
                    .bind(&secret_ref, version, &name, &session, &key)
                    .await
                {
                    Ok(lease_id) => Outcome::EnvironmentBound(EnvironmentBinding {
                        variable_name: name,
                        lease_id,
                    }),
                    Err(reason) => Outcome::Failed(reason),
                }
            }
            UseKind::CardCharge => {
                let Some(token) = item
                    .processor_token_ref
                    .as_deref()
                    .and_then(|raw| ProcessorTokenRef::parse(raw).ok())
                else {
                    return Ok(Outcome::Failed(UseFailureReason::ItemUnavailable));
                };
                let Some(amount) = attempt.charge() else {
                    return Ok(Outcome::Failed(UseFailureReason::ProcessorUnavailable));
                };
                match processors.payments.charge(&token, &amount, &key).await {
                    Ok(charge_ref) => Outcome::CardCharged(CardCharge { charge_ref, amount }),
                    Err(reason) => Outcome::Failed(reason),
                }
            }
        })
    }

    async fn complete(
        &self,
        attempt_id: &AttemptId,
        outcome: &Outcome,
        service: &CommandPrincipal,
        vault_id: Option<&str>,
        agent_id: &str,
    ) -> Result<(), ServiceError> {
        let vault = vault_id.unwrap_or_default();
        let attempt = self.attempt_state(attempt_id).await?;
        match attempt.use_kind() {
            Some(UseKind::LoginSignIn) => complete_attempt!(
                self,
                attempt_id,
                service,
                vault,
                agent_id,
                CompleteLoginSignIn,
                match outcome {
                    Outcome::LoginSignedIn(site) => UseOutcome::Succeeded(site.clone()),
                    Outcome::Failed(reason) => UseOutcome::Failed(*reason),
                    _ => return Err(ServiceError::Internal("outcome does not match the use".into())),
                }
            ),
            Some(UseKind::ContactFill) => complete_attempt!(
                self,
                attempt_id,
                service,
                vault,
                agent_id,
                CompleteContactFill,
                match outcome {
                    Outcome::ContactFilled => UseOutcome::Succeeded(()),
                    Outcome::Failed(reason) => UseOutcome::Failed(*reason),
                    _ => return Err(ServiceError::Internal("outcome does not match the use".into())),
                }
            ),
            Some(UseKind::EnvironmentBind) => complete_attempt!(
                self,
                attempt_id,
                service,
                vault,
                agent_id,
                CompleteEnvironmentSecretBind,
                match outcome {
                    Outcome::EnvironmentBound(binding) => UseOutcome::Succeeded(binding.clone()),
                    Outcome::Failed(reason) => UseOutcome::Failed(*reason),
                    _ => return Err(ServiceError::Internal("outcome does not match the use".into())),
                }
            ),
            Some(UseKind::CardCharge) => complete_attempt!(
                self,
                attempt_id,
                service,
                vault,
                agent_id,
                CompletePaymentCardCharge,
                match outcome {
                    Outcome::CardCharged(charge) => UseOutcome::Succeeded(charge.clone()),
                    Outcome::Failed(reason) => UseOutcome::Failed(*reason),
                    _ => return Err(ServiceError::Internal("outcome does not match the use".into())),
                }
            ),
            None => Err(ServiceError::Internal("attempt has no use kind".into())),
        }
    }

    /// Releases admissions whose item never reached its stream, and abandons
    /// secret writes that never finished (a crash between reserve and write).
    pub async fn sweep(&self) -> usize {
        if let Err(error) = self.refresh().await {
            tracing::warn!(%error, "could not catch up with the events stream");
            return 0;
        }
        let mut swept = 0;
        let stale = self.projection().stale_admissions(ADMISSION_GRACE);
        for (vault, item) in stale {
            let (Ok(vault_id), Ok(item_id)) = (VaultIdParse::parse(&vault), ItemId::parse(&item)) else {
                continue;
            };
            if Self::log("release_admission", &item, self.release(&vault_id, &item_id).await) {
                swept += 1;
            }
        }
        let work = self.projection().todo().item_work();
        for (raw_id, step) in work {
            let key = format!("store-secret:{raw_id}");
            if step != ItemWork::StoreSecret {
                self.projection().clear_stalled(&key);
                continue;
            }
            if self.projection().stalled_for(&key) < ADMISSION_GRACE {
                continue;
            }
            let Ok(item_id) = ItemId::parse(&raw_id) else { continue };
            if Self::log("abandon_write", &raw_id, self.abandon_write(&item_id).await) {
                self.projection().clear_stalled(&key);
                swept += 1;
            }
        }
        swept
    }

    async fn abandon_write(&self, item_id: &ItemId) -> Result<(), ServiceError> {
        let item = self.item_state(item_id).await?;
        let Some(vault_id) = item.vault_id() else { return Ok(()) };
        let service = self.service_principal()?;
        if item.lifecycle() == Some(trogon_agent_vault_domain::item::ItemLifecycle::Reserved) && !item.secret_stored() {
            self.run_item(
                &StoreVaultItemSecret {
                    item_id: item_id.clone(),
                    write: SecretWrite::Failed(SecretWriteFailure::Unavailable),
                },
                &service,
            )
            .await?;
        }
        if item.kind() != Some(ItemKind::PaymentCard) {
            self.run_item(
                &DestroyVaultItem {
                    item_id: item_id.clone(),
                },
                &service,
            )
            .await?;
            self.finish_destruction(&vault_id, item_id, None).await?;
        }
        Ok(())
    }
}

fn attempt_id_of(attempt: &trogon_agent_vault_domain::attempt::AttemptState) -> Result<AttemptId, PortError> {
    attempt
        .attempt_id()
        .ok_or_else(|| PortError::Rejected("attempt has no id".into()))
}

type VaultIdParse = trogon_agent_vault_domain::domain::VaultId;

enum Outcome {
    LoginSignedIn(Website),
    ContactFilled,
    EnvironmentBound(EnvironmentBinding),
    CardCharged(CardCharge),
    Failed(UseFailureReason),
}
