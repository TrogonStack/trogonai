//! Item-stream commands. First events use `NoStream` so an item id is created
//! once; every later transition uses `StreamUnchanged` so two writers cannot both
//! move the same item (ADR#0119, section 5).

use trogon_decider::{Active, Decider, Decision, Events, WritePrecondition};
use trogonai_agent_vault_proto::v1alpha1;

use super::state::{CardStage, ItemLifecycle, ItemState};
use crate::domain::{
    CaptureRef, CardEffect, CardExpiry, CardRejectionReason, DispatchId, ItemId, ItemKind, Label, LastFour,
    ProcessorTokenRef, ProfileId, ReplacementFailureReason, SecretRef, SecretVersion, SecretWriteFailure, UsageHint,
    VariableName, Websites, WriteAbortReason,
};
use crate::evidence::{AdmissionEvidence, AdmittedItem};
use crate::vault::Admission;

fn item_event(payload: impl Into<trogonai_agent_vault_proto::VaultItemEventCase>) -> v1alpha1::VaultItemEvent {
    v1alpha1::VaultItemEvent {
        event: Some(payload.into()),
    }
}

fn hint(usage_hint: &Option<UsageHint>) -> Option<String> {
    usage_hint.as_ref().map(|hint| hint.as_str().to_string())
}

/// Why an `Add*` command was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AddItemError {
    #[error("item '{item_id}' already has a stream")]
    AlreadyReserved { item_id: ItemId },
    #[error("item '{item_id}' was admitted as a {admitted} item, not a {requested} item")]
    KindMismatch {
        item_id: ItemId,
        admitted: &'static str,
        requested: &'static str,
    },
}

impl AddItemError {
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::AlreadyReserved { .. } => "ITEM_ALREADY_EXISTS",
            Self::KindMismatch { .. } => "ITEM_KIND_MISMATCH",
        }
    }
}

fn admitted_item(evidence: AdmissionEvidence, requested: ItemKind) -> Result<AdmittedItem, AddItemError> {
    let (item, admission) = evidence.into_admission();
    if admission.kind() != requested {
        return Err(AddItemError::KindMismatch {
            item_id: item.item_id,
            admitted: admission.kind().as_str(),
            requested: requested.as_str(),
        });
    }
    Ok(item)
}

macro_rules! add_decider {
    ($command:ty) => {
        impl Decider for $command {
            type StreamId = ItemId;
            type State = ItemState;
            type Event = v1alpha1::VaultItemEvent;
            type DecideError = AddItemError;
            const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::NoStream;

            fn stream_id(&self) -> &Self::StreamId {
                &self.item.item_id
            }

            fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
                if state.exists() {
                    return Err(AddItemError::AlreadyReserved {
                        item_id: command.item.item_id.clone(),
                    });
                }
                Ok(command.reservation())
            }
        }
    };
}

/// Reserves a login: a profile, the sites it signs in to, and an optional hint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddLogin {
    item: AdmittedItem,
    profile_id: ProfileId,
    websites: Websites,
    usage_hint: Option<UsageHint>,
}

impl AddLogin {
    pub fn new(
        evidence: AdmissionEvidence,
        profile_id: ProfileId,
        websites: Websites,
        usage_hint: Option<UsageHint>,
    ) -> Result<Self, AddItemError> {
        let item = admitted_item(evidence, ItemKind::Login)?;
        Ok(Self {
            item,
            profile_id,
            websites,
            usage_hint,
        })
    }

    fn reservation(&self) -> Decision<Self> {
        Decision::event(item_event(v1alpha1::LoginReserved {
            item_id: self.item.item_id.to_proto().into(),
            vault_id: self.item.vault_id.to_proto().into(),
            project_id: self.item.project_id.to_proto().into(),
            profile_id: self.profile_id.to_proto().into(),
            websites: self.websites.to_proto(),
            usage_hint: hint(&self.usage_hint),
        }))
    }
}
add_decider!(AddLogin);

/// Reserves a payment card. Nothing about the card is known yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddPaymentCard {
    item: AdmittedItem,
    profile_id: ProfileId,
    /// The capture the Card Capture Processor tokenizes. A handle, not card
    /// material.
    capture_ref: Option<CaptureRef>,
    usage_hint: Option<UsageHint>,
}

impl AddPaymentCard {
    pub fn new(
        evidence: AdmissionEvidence,
        profile_id: ProfileId,
        capture_ref: Option<CaptureRef>,
        usage_hint: Option<UsageHint>,
    ) -> Result<Self, AddItemError> {
        let item = admitted_item(evidence, ItemKind::PaymentCard)?;
        Ok(Self {
            item,
            profile_id,
            capture_ref,
            usage_hint,
        })
    }

    fn reservation(&self) -> Decision<Self> {
        Decision::event(item_event(v1alpha1::PaymentCardReserved {
            item_id: self.item.item_id.to_proto().into(),
            vault_id: self.item.vault_id.to_proto().into(),
            project_id: self.item.project_id.to_proto().into(),
            profile_id: self.profile_id.to_proto().into(),
            usage_hint: hint(&self.usage_hint),
            capture_ref: self.capture_ref.as_ref().map(|capture| capture.as_str().to_string()),
        }))
    }
}
add_decider!(AddPaymentCard);

/// Adds a contact. It holds nothing in the Secret Store, so it is reserved and
/// activated in one decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddContact {
    item: AdmittedItem,
    profile_id: ProfileId,
    usage_hint: Option<UsageHint>,
}

impl AddContact {
    pub fn new(
        evidence: AdmissionEvidence,
        profile_id: ProfileId,
        usage_hint: Option<UsageHint>,
    ) -> Result<Self, AddItemError> {
        let item = admitted_item(evidence, ItemKind::Contact)?;
        Ok(Self {
            item,
            profile_id,
            usage_hint,
        })
    }

    fn reservation(&self) -> Decision<Self> {
        let item_id = &self.item.item_id;
        Decision::events(Events::from_first(
            item_event(v1alpha1::ContactReserved {
                item_id: item_id.to_proto().into(),
                vault_id: self.item.vault_id.to_proto().into(),
                project_id: self.item.project_id.to_proto().into(),
                profile_id: self.profile_id.to_proto().into(),
                usage_hint: hint(&self.usage_hint),
            }),
            vec![item_event(v1alpha1::VaultItemActivated {
                item_id: item_id.to_proto().into(),
            })],
        ))
    }
}
add_decider!(AddContact);

/// Reserves an environment secret. The variable name comes from the admission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddEnvironmentSecret {
    item: AdmittedItem,
    variable_name: VariableName,
    label: Option<Label>,
    usage_hint: Option<UsageHint>,
}

impl AddEnvironmentSecret {
    pub fn new(
        evidence: AdmissionEvidence,
        label: Option<Label>,
        usage_hint: Option<UsageHint>,
    ) -> Result<Self, AddItemError> {
        let (item, admission) = evidence.into_admission();
        let Admission::EnvironmentSecret(variable_name) = admission else {
            return Err(AddItemError::KindMismatch {
                item_id: item.item_id,
                admitted: admission.kind().as_str(),
                requested: ItemKind::EnvironmentSecret.as_str(),
            });
        };
        Ok(Self {
            item,
            variable_name,
            label,
            usage_hint,
        })
    }

    fn reservation(&self) -> Decision<Self> {
        Decision::event(item_event(v1alpha1::EnvironmentSecretReserved {
            item_id: self.item.item_id.to_proto().into(),
            vault_id: self.item.vault_id.to_proto().into(),
            project_id: self.item.project_id.to_proto().into(),
            variable_name: self.variable_name.as_str().to_string(),
            label: self.label.as_ref().map(|label| label.as_str().to_string()),
            usage_hint: hint(&self.usage_hint),
        }))
    }
}
add_decider!(AddEnvironmentSecret);

/// Why a transition on an existing item was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ItemCommandError {
    #[error("item '{item_id}' has no stream")]
    NotFound { item_id: ItemId },
    #[error("item '{item_id}' is {lifecycle} and cannot take this command")]
    WrongLifecycle { item_id: ItemId, lifecycle: &'static str },
    #[error("item '{item_id}' is a {kind} item and cannot take this command")]
    WrongKind { item_id: ItemId, kind: &'static str },
    #[error("item '{item_id}' already has its secret stored")]
    SecretAlreadyStored { item_id: ItemId },
    #[error("item '{item_id}' has no stored secret to activate")]
    SecretNotStored { item_id: ItemId },
    #[error("item '{item_id}' is a card that has not been verified")]
    CardNotVerified { item_id: ItemId },
    #[error("item '{item_id}' card is not at the stage this command needs")]
    CardOutOfOrder { item_id: ItemId },
    #[error("item '{item_id}' card holds another processor token")]
    ForeignToken { item_id: ItemId },
    #[error("item '{item_id}' has exhausted its secret versions")]
    SecretVersionsExhausted { item_id: ItemId },
    #[error("item '{item_id}' has exhausted its card effect claims")]
    EffectClaimsExhausted { item_id: ItemId },
    #[error("item '{item_id}' has exhausted its card replacement numbers")]
    ReplacementsExhausted { item_id: ItemId },
    #[error("item '{item_id}' secret version must be {expected}")]
    SecretVersionOutOfOrder { item_id: ItemId, expected: u32 },
    #[error("item '{item_id}' has no {effect} call due")]
    EffectNotDue { item_id: ItemId, effect: &'static str },
    #[error("item '{item_id}' card already has a replacement in progress")]
    ReplacementPending { item_id: ItemId },
    #[error("item '{item_id}' card has no replacement awaiting this step")]
    NoReplacementDue { item_id: ItemId },
    #[error("item '{item_id}' {effect} call is at claim {actual}, not {expected}")]
    EffectClaimMoved {
        item_id: ItemId,
        effect: &'static str,
        expected: u32,
        actual: u32,
    },
}

impl ItemCommandError {
    pub const fn reason_code(&self) -> &'static str {
        match self {
            Self::NotFound { .. } => "ITEM_NOT_FOUND",
            Self::WrongLifecycle { .. } => "ITEM_WRONG_LIFECYCLE",
            Self::WrongKind { .. } => "ITEM_WRONG_KIND",
            Self::SecretAlreadyStored { .. } => "SECRET_ALREADY_STORED",
            Self::SecretNotStored { .. } => "SECRET_NOT_STORED",
            Self::CardNotVerified { .. } => "CARD_NOT_VERIFIED",
            Self::CardOutOfOrder { .. } => "CARD_OUT_OF_ORDER",
            Self::ForeignToken { .. } => "CARD_FOREIGN_TOKEN",
            Self::SecretVersionOutOfOrder { .. } => "SECRET_VERSION_OUT_OF_ORDER",
            Self::SecretVersionsExhausted { .. } => "SECRET_VERSIONS_EXHAUSTED",
            Self::EffectClaimsExhausted { .. } => "CARD_EFFECT_CLAIMS_EXHAUSTED",
            Self::ReplacementsExhausted { .. } => "CARD_REPLACEMENTS_EXHAUSTED",
            Self::ReplacementPending { .. } => "CARD_REPLACEMENT_PENDING",
            Self::NoReplacementDue { .. } => "CARD_REPLACEMENT_NOT_DUE",
            Self::EffectNotDue { .. } => "CARD_EFFECT_NOT_DUE",
            Self::EffectClaimMoved { .. } => "CARD_EFFECT_CLAIM_MOVED",
        }
    }
}

fn existing(state: &ItemState, item_id: &ItemId) -> Result<(ItemLifecycle, ItemKind), ItemCommandError> {
    match (state.lifecycle(), state.kind()) {
        (Some(lifecycle), Some(kind)) => Ok((lifecycle, kind)),
        _ => Err(ItemCommandError::NotFound {
            item_id: item_id.clone(),
        }),
    }
}

fn require_lifecycle(
    item_id: &ItemId,
    actual: ItemLifecycle,
    allowed: &[ItemLifecycle],
) -> Result<(), ItemCommandError> {
    if allowed.contains(&actual) {
        Ok(())
    } else {
        Err(ItemCommandError::WrongLifecycle {
            item_id: item_id.clone(),
            lifecycle: actual.as_str(),
        })
    }
}

fn aborted(item_id: &ItemId, reason: WriteAbortReason) -> v1alpha1::VaultItemEvent {
    item_event(v1alpha1::VaultItemWriteAborted {
        item_id: item_id.to_proto().into(),
        reason: reason.to_proto(),
    })
}

macro_rules! item_decider {
    ($command:ty, $error:ty) => {
        impl Decider for $command {
            type StreamId = ItemId;
            type State = ItemState;
            type Event = v1alpha1::VaultItemEvent;
            type DecideError = $error;
            const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

            fn stream_id(&self) -> &Self::StreamId {
                &self.item_id
            }

            fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
                command.decide_item(state.into_state())
            }
        }
    };
}

/// What the Secret Store answered to a write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretWrite {
    Stored { secret_ref: SecretRef },
    Failed(SecretWriteFailure),
}

/// Records the Secret Store's answer to the first write of a login or
/// environment secret: stored, or the write is abandoned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreVaultItemSecret {
    pub item_id: ItemId,
    pub write: SecretWrite,
}

impl StoreVaultItemSecret {
    fn decide_item(&self, state: &ItemState) -> Result<Decision<Self>, ItemCommandError> {
        let (lifecycle, kind) = existing(state, &self.item_id)?;
        require_lifecycle(&self.item_id, lifecycle, &[ItemLifecycle::Reserved])?;
        if !kind.holds_secret() {
            return Err(ItemCommandError::WrongKind {
                item_id: self.item_id.clone(),
                kind: kind.as_str(),
            });
        }
        if state.secret_stored() {
            return Err(ItemCommandError::SecretAlreadyStored {
                item_id: self.item_id.clone(),
            });
        }
        Ok(Decision::event(match &self.write {
            SecretWrite::Stored { secret_ref } => item_event(v1alpha1::VaultItemSecretStored {
                item_id: self.item_id.to_proto().into(),
                secret_ref: secret_ref.as_str().to_string(),
                secret_version: SecretVersion::FIRST.get(),
            }),
            SecretWrite::Failed(failure) => aborted(&self.item_id, failure.abort_reason()),
        }))
    }
}
item_decider!(StoreVaultItemSecret, ItemCommandError);

/// What the card processor answered to tokenization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tokenization {
    Tokenized {
        token_ref: ProcessorTokenRef,
        last_four: LastFour,
        expiry: CardExpiry,
    },
    ProcessorUnavailable,
}

/// Claims one outward call for a payment card (tokenize, verify or forget) for
/// one processor instance, before the call is made.
///
/// The first claim of an effect carries `claims_seen: 0`; a takeover of a claim
/// that went quiet carries the claim number it observed, so of several instances
/// racing for it only one append wins. Time is not decided here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimPaymentCardEffect {
    pub item_id: ItemId,
    pub effect: CardEffect,
    pub dispatch_id: DispatchId,
    pub claims_seen: u32,
}

impl ClaimPaymentCardEffect {
    fn decide_item(&self, state: &ItemState) -> Result<Decision<Self>, ItemCommandError> {
        existing(state, &self.item_id)?;
        if !state.effect_due(self.effect) {
            return Err(ItemCommandError::EffectNotDue {
                item_id: self.item_id.clone(),
                effect: self.effect.as_str(),
            });
        }
        let actual = state.claims_of(self.effect);
        if actual != self.claims_seen {
            return Err(ItemCommandError::EffectClaimMoved {
                item_id: self.item_id.clone(),
                effect: self.effect.as_str(),
                expected: self.claims_seen,
                actual,
            });
        }
        Ok(Decision::event(item_event(v1alpha1::PaymentCardEffectDispatched {
            item_id: self.item_id.to_proto().into(),
            effect: self.effect.to_proto(),
            dispatch_id: self.dispatch_id.as_str().to_string(),
            claim_number: actual
                .checked_add(1)
                .ok_or_else(|| ItemCommandError::EffectClaimsExhausted {
                    item_id: self.item_id.clone(),
                })?,
        })))
    }
}
item_decider!(ClaimPaymentCardEffect, ItemCommandError);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenizePaymentCard {
    pub item_id: ItemId,
    pub tokenization: Tokenization,
}

impl TokenizePaymentCard {
    fn decide_item(&self, state: &ItemState) -> Result<Decision<Self>, ItemCommandError> {
        let (lifecycle, kind) = existing(state, &self.item_id)?;
        require_lifecycle(&self.item_id, lifecycle, &[ItemLifecycle::Reserved])?;
        if kind != ItemKind::PaymentCard {
            return Err(ItemCommandError::WrongKind {
                item_id: self.item_id.clone(),
                kind: kind.as_str(),
            });
        }
        if state.card_stage().is_some() {
            return Err(ItemCommandError::CardOutOfOrder {
                item_id: self.item_id.clone(),
            });
        }
        Ok(Decision::event(match &self.tokenization {
            Tokenization::Tokenized {
                token_ref,
                last_four,
                expiry,
            } => item_event(v1alpha1::PaymentCardTokenized {
                item_id: self.item_id.to_proto().into(),
                processor_token_ref: token_ref.as_str().to_string(),
                last_four: last_four.as_str().to_string(),
                expiry: expiry.to_proto().into(),
            }),
            Tokenization::ProcessorUnavailable => aborted(&self.item_id, WriteAbortReason::CardProcessorUnavailable),
        }))
    }
}
item_decider!(TokenizePaymentCard, ItemCommandError);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardVerification {
    Verified,
    Rejected(CardRejectionReason),
}

/// Records the processor's verdict on a tokenized card. A rejection also aborts
/// the write, in the same decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordPaymentCardVerification {
    pub item_id: ItemId,
    pub token_ref: ProcessorTokenRef,
    pub verification: CardVerification,
}

impl RecordPaymentCardVerification {
    fn decide_item(&self, state: &ItemState) -> Result<Decision<Self>, ItemCommandError> {
        let (lifecycle, _) = existing(state, &self.item_id)?;
        require_lifecycle(&self.item_id, lifecycle, &[ItemLifecycle::Reserved])?;
        if state.card_stage() != Some(CardStage::Tokenized) {
            return Err(ItemCommandError::CardOutOfOrder {
                item_id: self.item_id.clone(),
            });
        }
        if !state.holds_token(&self.token_ref) {
            return Err(ItemCommandError::ForeignToken {
                item_id: self.item_id.clone(),
            });
        }
        Ok(match &self.verification {
            CardVerification::Verified => Decision::event(item_event(v1alpha1::PaymentCardVerified {
                item_id: self.item_id.to_proto().into(),
                processor_token_ref: self.token_ref.as_str().to_string(),
            })),
            CardVerification::Rejected(reason) => Decision::events(Events::from_first(
                item_event(v1alpha1::PaymentCardRejected {
                    item_id: self.item_id.to_proto().into(),
                    reason: reason.to_proto(),
                }),
                vec![aborted(&self.item_id, WriteAbortReason::CardRejected)],
            )),
        })
    }
}
item_decider!(RecordPaymentCardVerification, ItemCommandError);

/// Makes a reserved item usable: its secret is stored, or its card verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivateVaultItem {
    pub item_id: ItemId,
}

impl ActivateVaultItem {
    fn decide_item(&self, state: &ItemState) -> Result<Decision<Self>, ItemCommandError> {
        let (lifecycle, kind) = existing(state, &self.item_id)?;
        require_lifecycle(&self.item_id, lifecycle, &[ItemLifecycle::Reserved])?;
        let ready = match kind {
            ItemKind::Login | ItemKind::EnvironmentSecret => {
                if !state.secret_stored() {
                    return Err(ItemCommandError::SecretNotStored {
                        item_id: self.item_id.clone(),
                    });
                }
                true
            }
            ItemKind::PaymentCard => state.card_stage() == Some(CardStage::Verified),
            ItemKind::Contact => true,
        };
        if !ready {
            return Err(ItemCommandError::CardNotVerified {
                item_id: self.item_id.clone(),
            });
        }
        Ok(Decision::event(item_event(v1alpha1::VaultItemActivated {
            item_id: self.item_id.to_proto().into(),
        })))
    }
}
item_decider!(ActivateVaultItem, ItemCommandError);

/// Replaces the stored secret of an active login or environment secret. The new
/// version must follow the current one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplaceVaultItemSecret {
    pub item_id: ItemId,
    pub secret_ref: SecretRef,
    pub version: SecretVersion,
}

impl ReplaceVaultItemSecret {
    fn decide_item(&self, state: &ItemState) -> Result<Decision<Self>, ItemCommandError> {
        let (lifecycle, kind) = existing(state, &self.item_id)?;
        require_lifecycle(&self.item_id, lifecycle, &[ItemLifecycle::Active])?;
        if !kind.holds_secret() {
            return Err(ItemCommandError::WrongKind {
                item_id: self.item_id.clone(),
                kind: kind.as_str(),
            });
        }
        let expected = state
            .secret_version()
            .and_then(|version| version.next().ok())
            .ok_or_else(|| ItemCommandError::SecretVersionsExhausted {
                item_id: self.item_id.clone(),
            })?;
        if self.version != expected {
            return Err(ItemCommandError::SecretVersionOutOfOrder {
                item_id: self.item_id.clone(),
                expected: expected.get(),
            });
        }
        Ok(Decision::event(item_event(v1alpha1::VaultItemSecretReplaced {
            item_id: self.item_id.to_proto().into(),
            secret_ref: self.secret_ref.as_str().to_string(),
            secret_version: self.version.get(),
        })))
    }
}
item_decider!(ReplaceVaultItemSecret, ItemCommandError);

fn require_card(item_id: &ItemId, kind: ItemKind) -> Result<(), ItemCommandError> {
    if kind == ItemKind::PaymentCard {
        Ok(())
    } else {
        Err(ItemCommandError::WrongKind {
            item_id: item_id.clone(),
            kind: kind.as_str(),
        })
    }
}

/// Replaces the card of an active payment card item with a new capture. The
/// card in use stays usable until the replacement is tokenized; only one
/// replacement is in progress at a time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplacePaymentCard {
    pub item_id: ItemId,
    /// The new capture the Card Capture Processor tokenizes. A handle, not
    /// card material.
    pub capture_ref: CaptureRef,
}

impl ReplacePaymentCard {
    fn decide_item(&self, state: &ItemState) -> Result<Decision<Self>, ItemCommandError> {
        let (lifecycle, kind) = existing(state, &self.item_id)?;
        require_lifecycle(&self.item_id, lifecycle, &[ItemLifecycle::Active])?;
        require_card(&self.item_id, kind)?;
        if state.replacement_pending() {
            return Err(ItemCommandError::ReplacementPending {
                item_id: self.item_id.clone(),
            });
        }
        Ok(Decision::event(item_event(v1alpha1::PaymentCardReplacementRequested {
            item_id: self.item_id.to_proto().into(),
            capture_ref: self.capture_ref.as_str().to_string(),
            replacement_number: state.replacement_number().checked_add(1).ok_or_else(|| {
                ItemCommandError::ReplacementsExhausted {
                    item_id: self.item_id.clone(),
                }
            })?,
        })))
    }
}
item_decider!(ReplacePaymentCard, ItemCommandError);

/// What the card processor answered to tokenizing a replacement capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReplacementTokenization {
    Tokenized {
        token_ref: ProcessorTokenRef,
        last_four: LastFour,
        expiry: CardExpiry,
    },
    /// The processor refused the capture; the card in use is unchanged.
    Refused,
}

/// Records the processor's answer to the replacement capture. A token is held
/// until the processor approves it, and the card in use does not change; a
/// refusal ends the replacement and leaves the card in use as it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenizeReplacementCard {
    pub item_id: ItemId,
    pub tokenization: ReplacementTokenization,
}

impl TokenizeReplacementCard {
    fn decide_item(&self, state: &ItemState) -> Result<Decision<Self>, ItemCommandError> {
        let (lifecycle, kind) = existing(state, &self.item_id)?;
        require_lifecycle(
            &self.item_id,
            lifecycle,
            &[ItemLifecycle::Active, ItemLifecycle::Disabled],
        )?;
        require_card(&self.item_id, kind)?;
        if state.replacement_capture_ref().is_none() {
            return Err(ItemCommandError::NoReplacementDue {
                item_id: self.item_id.clone(),
            });
        }
        let replacement_number = state.replacement_number();
        Ok(Decision::event(match &self.tokenization {
            ReplacementTokenization::Tokenized {
                token_ref,
                last_four,
                expiry,
            } => item_event(v1alpha1::PaymentCardReplacementTokenized {
                item_id: self.item_id.to_proto().into(),
                replacement_number,
                processor_token_ref: token_ref.as_str().to_string(),
                last_four: last_four.as_str().to_string(),
                expiry: expiry.to_proto().into(),
            }),
            ReplacementTokenization::Refused => item_event(v1alpha1::PaymentCardReplacementFailed {
                item_id: self.item_id.to_proto().into(),
                replacement_number,
                reason: ReplacementFailureReason::CaptureRefused.to_proto(),
            }),
        }))
    }
}
item_decider!(TokenizeReplacementCard, ItemCommandError);

/// What the card processor answered to approving the replacement token.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplacementVerification {
    /// The processor approved the card for later charges.
    Approved,
    /// The processor refused the card; the card in use stays active.
    Rejected(CardRejectionReason),
}

/// Records the processor's answer to approving the replacement token. An
/// approval makes the new card the card in use, with its display metadata; a
/// refusal records a typed failure and keeps the old card active.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyReplacementCard {
    pub item_id: ItemId,
    pub verification: ReplacementVerification,
}

impl VerifyReplacementCard {
    fn decide_item(&self, state: &ItemState) -> Result<Decision<Self>, ItemCommandError> {
        let (lifecycle, kind) = existing(state, &self.item_id)?;
        require_lifecycle(
            &self.item_id,
            lifecycle,
            &[ItemLifecycle::Active, ItemLifecycle::Disabled],
        )?;
        require_card(&self.item_id, kind)?;
        let Some(token_ref) = state.replacement_token_ref() else {
            return Err(ItemCommandError::NoReplacementDue {
                item_id: self.item_id.clone(),
            });
        };
        let replacement_number = state.replacement_number();
        Ok(Decision::event(match self.verification {
            ReplacementVerification::Approved => item_event(v1alpha1::PaymentCardReplacementVerified {
                item_id: self.item_id.to_proto().into(),
                replacement_number,
                processor_token_ref: token_ref.as_str().to_string(),
            }),
            ReplacementVerification::Rejected(reason) => item_event(v1alpha1::PaymentCardReplacementFailed {
                item_id: self.item_id.to_proto().into(),
                replacement_number,
                reason: ReplacementFailureReason::from(reason).to_proto(),
            }),
        }))
    }
}
item_decider!(VerifyReplacementCard, ItemCommandError);

/// Records that the processor forgot the token a replacement displaced or the
/// processor declined, which finishes the replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompleteCardReplacement {
    pub item_id: ItemId,
}

impl CompleteCardReplacement {
    fn decide_item(&self, state: &ItemState) -> Result<Decision<Self>, ItemCommandError> {
        let (lifecycle, kind) = existing(state, &self.item_id)?;
        require_lifecycle(
            &self.item_id,
            lifecycle,
            &[ItemLifecycle::Active, ItemLifecycle::Disabled],
        )?;
        require_card(&self.item_id, kind)?;
        if state.replaced_token_ref().is_none() {
            return Err(ItemCommandError::NoReplacementDue {
                item_id: self.item_id.clone(),
            });
        }
        Ok(Decision::event(item_event(v1alpha1::PaymentCardReplacementCompleted {
            item_id: self.item_id.to_proto().into(),
            replacement_number: state.replacement_number(),
        })))
    }
}
item_decider!(CompleteCardReplacement, ItemCommandError);

/// Schedules destruction of a disabled item or one whose write was abandoned.
/// A card whose replacement is in progress waits for it to finish, so the
/// token it displaced is not left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DestroyVaultItem {
    pub item_id: ItemId,
}

impl DestroyVaultItem {
    fn decide_item(&self, state: &ItemState) -> Result<Decision<Self>, ItemCommandError> {
        let (lifecycle, _) = existing(state, &self.item_id)?;
        require_lifecycle(
            &self.item_id,
            lifecycle,
            &[ItemLifecycle::Disabled, ItemLifecycle::WriteAborted],
        )?;
        if state.replacement_pending() {
            return Err(ItemCommandError::ReplacementPending {
                item_id: self.item_id.clone(),
            });
        }
        Ok(Decision::event(item_event(v1alpha1::VaultItemDestructionScheduled {
            item_id: self.item_id.to_proto().into(),
        })))
    }
}
item_decider!(DestroyVaultItem, ItemCommandError);

/// Rewrites the usage hint; `None` clears it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviseVaultItemHint {
    pub item_id: ItemId,
    pub usage_hint: Option<UsageHint>,
}

impl ReviseVaultItemHint {
    fn decide_item(&self, state: &ItemState) -> Result<Decision<Self>, ItemCommandError> {
        let (lifecycle, _) = existing(state, &self.item_id)?;
        require_lifecycle(
            &self.item_id,
            lifecycle,
            &[ItemLifecycle::Active, ItemLifecycle::Disabled],
        )?;
        Ok(Decision::event(item_event(v1alpha1::VaultItemHintRevised {
            item_id: self.item_id.to_proto().into(),
            usage_hint: hint(&self.usage_hint),
        })))
    }
}
item_decider!(ReviseVaultItemHint, ItemCommandError);

macro_rules! simple_transition {
    ($(#[$meta:meta])* $command:ident, $event:ident, [$($allowed:ident),+]) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct $command {
            pub item_id: ItemId,
        }

        impl $command {
            fn decide_item(&self, state: &ItemState) -> Result<Decision<Self>, ItemCommandError> {
                let (lifecycle, _) = existing(state, &self.item_id)?;
                require_lifecycle(&self.item_id, lifecycle, &[$(ItemLifecycle::$allowed),+])?;
                Ok(Decision::event(item_event(v1alpha1::$event {
                    item_id: self.item_id.to_proto().into(),
                })))
            }
        }
        item_decider!($command, ItemCommandError);
    };
}

simple_transition!(
    /// Stops grants being used without deleting the item.
    DisableVaultItem,
    VaultItemDisabled,
    [Active]
);
simple_transition!(
    /// Makes a disabled item usable again.
    EnableVaultItem,
    VaultItemEnabled,
    [Disabled]
);
simple_transition!(
    /// Records that the Secret Store and processor material is gone.
    CompleteVaultItemDestruction,
    VaultItemDestroyed,
    [DestructionScheduled]
);
