use std::ops::Deref;

use buffa::{EnumValue, MessageField};
use trogon_decider::{Evolve, StateSnapshot, Terminal, TerminalCheck};
use trogonai_agent_vault_proto::{
    VaultItemEventCase as Case, state_v1alpha1 as state, types_v1alpha1 as types, v1alpha1,
};

use crate::StateInvariantError;
use crate::domain::{
    CaptureRef, CardEffect, DispatchId, ItemId, ItemKind, LastFour, ProcessorTokenRef, ProjectId,
    ReplacementFailureReason, SecretVersion, VaultId,
};

mod validate;

/// Where an item is in its life (ADR#0119 and the event model's section 10).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ItemLifecycle {
    Reserved,
    Active,
    Disabled,
    WriteAborted,
    DestructionScheduled,
    Destroyed,
}

impl ItemLifecycle {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Reserved => "reserved",
            Self::Active => "active",
            Self::Disabled => "disabled",
            Self::WriteAborted => "write_aborted",
            Self::DestructionScheduled => "destruction_scheduled",
            Self::Destroyed => "destroyed",
        }
    }

    pub const fn to_proto_enum(self) -> state::VaultItemLifecycle {
        match self {
            Self::Reserved => state::VaultItemLifecycle::VAULT_ITEM_LIFECYCLE_RESERVED,
            Self::Active => state::VaultItemLifecycle::VAULT_ITEM_LIFECYCLE_ACTIVE,
            Self::Disabled => state::VaultItemLifecycle::VAULT_ITEM_LIFECYCLE_DISABLED,
            Self::WriteAborted => state::VaultItemLifecycle::VAULT_ITEM_LIFECYCLE_WRITE_ABORTED,
            Self::DestructionScheduled => state::VaultItemLifecycle::VAULT_ITEM_LIFECYCLE_DESTRUCTION_SCHEDULED,
            Self::Destroyed => state::VaultItemLifecycle::VAULT_ITEM_LIFECYCLE_DESTROYED,
        }
    }

    fn from_proto(value: &EnumValue<state::VaultItemLifecycle>) -> Option<Self> {
        Some(match value.as_known()? {
            state::VaultItemLifecycle::VAULT_ITEM_LIFECYCLE_RESERVED => Self::Reserved,
            state::VaultItemLifecycle::VAULT_ITEM_LIFECYCLE_ACTIVE => Self::Active,
            state::VaultItemLifecycle::VAULT_ITEM_LIFECYCLE_DISABLED => Self::Disabled,
            state::VaultItemLifecycle::VAULT_ITEM_LIFECYCLE_WRITE_ABORTED => Self::WriteAborted,
            state::VaultItemLifecycle::VAULT_ITEM_LIFECYCLE_DESTRUCTION_SCHEDULED => Self::DestructionScheduled,
            state::VaultItemLifecycle::VAULT_ITEM_LIFECYCLE_DESTROYED => Self::Destroyed,
            state::VaultItemLifecycle::VAULT_ITEM_LIFECYCLE_UNSPECIFIED => return None,
        })
    }
}

/// How far a payment card got with the processors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CardStage {
    Tokenized,
    Verified,
    Rejected,
}

impl CardStage {
    const fn to_proto_enum(self) -> state::PaymentCardStage {
        match self {
            Self::Tokenized => state::PaymentCardStage::PAYMENT_CARD_STAGE_TOKENIZED,
            Self::Verified => state::PaymentCardStage::PAYMENT_CARD_STAGE_VERIFIED,
            Self::Rejected => state::PaymentCardStage::PAYMENT_CARD_STAGE_REJECTED,
        }
    }

    fn from_proto(value: &EnumValue<state::PaymentCardStage>) -> Option<Self> {
        Some(match value.as_known()? {
            state::PaymentCardStage::PAYMENT_CARD_STAGE_TOKENIZED => Self::Tokenized,
            state::PaymentCardStage::PAYMENT_CARD_STAGE_VERIFIED => Self::Verified,
            state::PaymentCardStage::PAYMENT_CARD_STAGE_REJECTED => Self::Rejected,
            state::PaymentCardStage::PAYMENT_CARD_STAGE_UNSPECIFIED => return None,
        })
    }
}

/// Replayed state of one `VaultItem` stream. Holds references and descriptive
/// text only; no secret material is ever in it.
#[repr(transparent)]
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "state::VaultItemState")]
pub struct ItemState(state::VaultItemState);

impl ItemState {
    /// Whether a `*Reserved` event exists on this stream.
    pub fn exists(&self) -> bool {
        self.0.item_id.is_set()
    }

    pub fn item_id(&self) -> Option<ItemId> {
        self.0.item_id.as_option().and_then(|id| ItemId::try_from(id).ok())
    }

    pub fn vault_id(&self) -> Option<VaultId> {
        self.0.vault_id.as_option().and_then(|id| VaultId::try_from(id).ok())
    }

    pub fn project_id(&self) -> Option<ProjectId> {
        self.0
            .project_id
            .as_option()
            .and_then(|id| ProjectId::try_from(id).ok())
    }

    pub fn kind(&self) -> Option<ItemKind> {
        self.0.item_kind.as_ref().and_then(|kind| ItemKind::try_from(kind).ok())
    }

    pub fn lifecycle(&self) -> Option<ItemLifecycle> {
        self.0.lifecycle.as_ref().and_then(ItemLifecycle::from_proto)
    }

    pub fn is_active(&self) -> bool {
        self.lifecycle() == Some(ItemLifecycle::Active)
    }

    pub fn secret_stored(&self) -> bool {
        self.0.secret_stored.unwrap_or(false)
    }

    pub fn secret_version(&self) -> Option<SecretVersion> {
        self.0
            .secret_version
            .and_then(|version| SecretVersion::new(version).ok())
    }

    pub fn card_stage(&self) -> Option<CardStage> {
        self.0.card_stage.as_ref().and_then(CardStage::from_proto)
    }

    /// The capture a reserved card awaits tokenization for.
    pub fn capture_ref(&self) -> Option<CaptureRef> {
        self.0
            .capture_ref
            .as_deref()
            .and_then(|raw| CaptureRef::parse(raw).ok())
    }

    /// The capture of the replacement awaiting tokenization.
    pub fn replacement_capture_ref(&self) -> Option<CaptureRef> {
        self.0
            .replacement_capture_ref
            .as_deref()
            .and_then(|raw| CaptureRef::parse(raw).ok())
    }

    /// The token a replacement displaced, awaiting being forgotten.
    pub fn replaced_token_ref(&self) -> Option<ProcessorTokenRef> {
        self.0
            .replaced_token_ref
            .as_deref()
            .and_then(|raw| ProcessorTokenRef::parse(raw).ok())
    }

    /// How many replacements of the card were requested. Zero before the first.
    pub fn replacement_number(&self) -> u32 {
        self.0.replacement_number.unwrap_or(0)
    }

    /// The token of the replacement card, held until the processor approves it.
    /// The card in use is unchanged while it is held.
    pub fn replacement_token_ref(&self) -> Option<ProcessorTokenRef> {
        self.0
            .replacement_token_ref
            .as_deref()
            .and_then(|raw| ProcessorTokenRef::parse(raw).ok())
    }

    /// The last four digits of the replacement card awaiting approval.
    pub fn replacement_last_four(&self) -> Option<LastFour> {
        self.0
            .replacement_last_four
            .as_deref()
            .and_then(|raw| LastFour::parse(raw).ok())
    }

    /// Why the latest replacement ended without switching the card in use.
    /// Cleared when the next replacement starts or one succeeds.
    pub fn last_replacement_failure(&self) -> Option<ReplacementFailureReason> {
        self.0
            .last_replacement_failure
            .as_ref()
            .and_then(|reason| ReplacementFailureReason::try_from(reason).ok())
    }

    /// Whether a replacement still awaits tokenization, the processor's
    /// approval, or the forgetting of a token it left behind.
    pub fn replacement_pending(&self) -> bool {
        self.0.replacement_capture_ref.is_some()
            || self.0.replacement_token_ref.is_some()
            || self.0.replaced_token_ref.is_some()
    }

    pub fn holds_token(&self, token: &ProcessorTokenRef) -> bool {
        self.0.processor_token_ref.as_deref() == Some(token.as_str())
    }

    /// Whether the outward call of `effect` is due: the item is in the state that
    /// call exists to move forward.
    pub fn effect_due(&self, effect: CardEffect) -> bool {
        if self.kind() != Some(ItemKind::PaymentCard) {
            return false;
        }
        match (effect, self.lifecycle()) {
            (CardEffect::Tokenize, Some(ItemLifecycle::Reserved)) => self.card_stage().is_none(),
            (CardEffect::Verify, Some(ItemLifecycle::Reserved)) => self.card_stage() == Some(CardStage::Tokenized),
            (CardEffect::Forget, Some(ItemLifecycle::DestructionScheduled)) => self.0.processor_token_ref.is_some(),
            (CardEffect::ReplaceTokenize, Some(ItemLifecycle::Active | ItemLifecycle::Disabled)) => {
                self.0.replacement_capture_ref.is_some()
            }
            (CardEffect::ReplaceVerify, Some(ItemLifecycle::Active | ItemLifecycle::Disabled)) => {
                self.0.replacement_token_ref.is_some()
            }
            (CardEffect::ReplaceForget, Some(ItemLifecycle::Active | ItemLifecycle::Disabled)) => {
                self.0.replaced_token_ref.is_some()
            }
            _ => false,
        }
    }

    /// How many times `effect` has been claimed. Zero until its first claim.
    pub fn claims_of(&self, effect: CardEffect) -> u32 {
        let latest = self
            .0
            .claim_effect
            .as_ref()
            .and_then(|raw| CardEffect::try_from(raw).ok());
        if latest == Some(effect) {
            self.0.claim_number.unwrap_or(0)
        } else {
            0
        }
    }

    /// The processor instance that holds the latest claim of `effect`.
    pub fn claim_holder(&self, effect: CardEffect) -> Option<DispatchId> {
        if self.claims_of(effect) == 0 {
            return None;
        }
        self.0
            .claim_dispatch_id
            .as_deref()
            .and_then(|raw| DispatchId::parse(raw).ok())
    }

    pub fn usage_hint(&self) -> Option<&str> {
        self.0.usage_hint.as_deref()
    }
}

impl Deref for ItemState {
    type Target = state::VaultItemState;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl TryFrom<state::VaultItemState> for ItemState {
    type Error = StateInvariantError;

    fn try_from(value: state::VaultItemState) -> Result<Self, Self::Error> {
        let state = Self(value);
        if state.0 != state::VaultItemState::default() {
            state.validate()?;
        }
        Ok(state)
    }
}

impl From<ItemState> for state::VaultItemState {
    fn from(value: ItemState) -> Self {
        value.0
    }
}

impl AsRef<state::VaultItemState> for ItemState {
    fn as_ref(&self) -> &state::VaultItemState {
        &self.0
    }
}

impl StateSnapshot for ItemState {
    type Payload = state::VaultItemState;
}

/// A history no valid command could have produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EvolveError {
    #[error(transparent)]
    InvalidState(#[from] StateInvariantError),
    #[error("vault item event carries no event case")]
    MissingEvent,
    #[error("vault item event is missing {0}")]
    MissingField(&'static str),
    #[error("vault item was already reserved")]
    AlreadyReserved,
    #[error("vault item event arrived before a Reserved event")]
    NotReserved,
    #[error("vault item event names another item")]
    ForeignItem,
    #[error("vault item event is not allowed while the item is {lifecycle}")]
    WrongLifecycle { lifecycle: &'static str },
    #[error("vault item event does not apply to a {kind} item")]
    WrongKind { kind: &'static str },
    #[error("vault item secret was already stored")]
    SecretAlreadyStored,
    #[error("vault item secret version does not follow the stored version")]
    SecretVersionOutOfOrder,
    #[error("payment card event arrived out of order")]
    CardOutOfOrder,
    #[error("payment card event names another token")]
    ForeignToken,
    #[error("payment card effect claim does not apply now, or does not follow the last claim")]
    ClaimOutOfOrder,
    #[error("payment card replacement event does not follow the replacement in progress")]
    ReplacementOutOfOrder,
}

/// How the vault item ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VaultItemTerminalReason {
    /// The item was permanently destroyed.
    Destroyed,
}

impl Terminal for ItemState {
    type Reason = VaultItemTerminalReason;

    fn terminal_reason(state: TerminalCheck<Self>) -> Option<Self::Reason> {
        (state.lifecycle()? == ItemLifecycle::Destroyed).then_some(VaultItemTerminalReason::Destroyed)
    }
}

macro_rules! req {
    ($field:expr, $name:literal) => {
        $field.as_option().ok_or(EvolveError::MissingField($name))?
    };
}

fn reserve(
    state: &mut state::VaultItemState,
    item_id: &types::ItemId,
    vault_id: &types::VaultId,
    project_id: &types::ProjectId,
    kind: ItemKind,
) -> Result<(), EvolveError> {
    if state.item_id.is_set() {
        return Err(EvolveError::AlreadyReserved);
    }
    state.item_id = MessageField::some(item_id.clone());
    state.vault_id = MessageField::some(vault_id.clone());
    state.project_id = MessageField::some(project_id.clone());
    state.item_kind = Some(kind.to_proto());
    state.lifecycle = Some(EnumValue::from(ItemLifecycle::Reserved.to_proto_enum()));
    Ok(())
}

/// A replacement phase starts and ends with no claim on record, so each phase's
/// claim numbers count from one.
fn clear_claim(state: &mut state::VaultItemState) {
    state.claim_effect = None;
    state.claim_number = None;
    state.claim_dispatch_id = None;
}

pub fn evolve(
    state: state::VaultItemState,
    event: &v1alpha1::VaultItemEvent,
) -> Result<state::VaultItemState, EvolveError> {
    ItemState::try_from(state)?.evolve(event).map(Into::into)
}

impl Evolve<v1alpha1::VaultItemEvent> for ItemState {
    type Error = EvolveError;

    fn evolve(self, event: &v1alpha1::VaultItemEvent) -> Result<Self, Self::Error> {
        let mut evolved = self;
        let state = &mut evolved.0;
        let case = event.event.as_ref().ok_or(EvolveError::MissingEvent)?;
        match case {
            Case::LoginReserved(e) => {
                reserve(
                    state,
                    req!(e.item_id, "item_id"),
                    req!(e.vault_id, "vault_id"),
                    req!(e.project_id, "project_id"),
                    ItemKind::Login,
                )?;
                state.profile_id = MessageField::some(req!(e.profile_id, "profile_id").clone());
                state.websites = e.websites.clone();
                state.usage_hint = e.usage_hint.clone();
                evolved.validate()?;
                return Ok(evolved);
            }
            Case::PaymentCardReserved(e) => {
                reserve(
                    state,
                    req!(e.item_id, "item_id"),
                    req!(e.vault_id, "vault_id"),
                    req!(e.project_id, "project_id"),
                    ItemKind::PaymentCard,
                )?;
                state.profile_id = MessageField::some(req!(e.profile_id, "profile_id").clone());
                state.usage_hint = e.usage_hint.clone();
                state.capture_ref = e.capture_ref.clone();
                evolved.validate()?;
                return Ok(evolved);
            }
            Case::ContactReserved(e) => {
                reserve(
                    state,
                    req!(e.item_id, "item_id"),
                    req!(e.vault_id, "vault_id"),
                    req!(e.project_id, "project_id"),
                    ItemKind::Contact,
                )?;
                state.profile_id = MessageField::some(req!(e.profile_id, "profile_id").clone());
                state.usage_hint = e.usage_hint.clone();
                evolved.validate()?;
                return Ok(evolved);
            }
            Case::EnvironmentSecretReserved(e) => {
                reserve(
                    state,
                    req!(e.item_id, "item_id"),
                    req!(e.vault_id, "vault_id"),
                    req!(e.project_id, "project_id"),
                    ItemKind::EnvironmentSecret,
                )?;
                state.variable_name = Some(e.variable_name.clone());
                state.label = e.label.clone();
                state.usage_hint = e.usage_hint.clone();
                evolved.validate()?;
                return Ok(evolved);
            }
            _ => {}
        }

        let lifecycle = evolved.lifecycle().ok_or(EvolveError::NotReserved)?;
        let kind = evolved.kind().ok_or(EvolveError::NotReserved)?;
        let named = match case {
            Case::VaultItemSecretStored(e) => &e.item_id,
            Case::VaultItemSecretReplaced(e) => &e.item_id,
            Case::PaymentCardTokenized(e) => &e.item_id,
            Case::PaymentCardVerified(e) => &e.item_id,
            Case::PaymentCardRejected(e) => &e.item_id,
            Case::PaymentCardEffectDispatched(e) => &e.item_id,
            Case::PaymentCardReplacementRequested(e) => &e.item_id,
            Case::PaymentCardReplacementTokenized(e) => &e.item_id,
            Case::PaymentCardReplacementVerified(e) => &e.item_id,
            Case::PaymentCardReplacementFailed(e) => &e.item_id,
            Case::PaymentCardReplacementCompleted(e) => &e.item_id,
            Case::VaultItemActivated(e) => &e.item_id,
            Case::VaultItemHintRevised(e) => &e.item_id,
            Case::VaultItemDisabled(e) => &e.item_id,
            Case::VaultItemEnabled(e) => &e.item_id,
            Case::VaultItemWriteAborted(e) => &e.item_id,
            Case::VaultItemDestructionScheduled(e) => &e.item_id,
            Case::VaultItemDestroyed(e) => &e.item_id,
            Case::LoginReserved(_)
            | Case::PaymentCardReserved(_)
            | Case::ContactReserved(_)
            | Case::EnvironmentSecretReserved(_) => return Err(EvolveError::AlreadyReserved),
        };
        let named = req!(named, "item_id");
        let stored = req!(evolved.0.item_id, "item_id");
        if !ItemId::try_from(named).is_ok_and(|item_id| item_id.matches(stored)) {
            return Err(EvolveError::ForeignItem);
        }
        let wrong_lifecycle = || EvolveError::WrongLifecycle {
            lifecycle: lifecycle.as_str(),
        };
        let require = |expected: ItemLifecycle| {
            if lifecycle == expected {
                Ok(())
            } else {
                Err(wrong_lifecycle())
            }
        };
        let wrong_kind = || EvolveError::WrongKind { kind: kind.as_str() };

        match case {
            Case::VaultItemSecretStored(e) => {
                require(ItemLifecycle::Reserved)?;
                if !kind.holds_secret() {
                    return Err(wrong_kind());
                }
                if evolved.secret_stored() {
                    return Err(EvolveError::SecretAlreadyStored);
                }
                if e.secret_version != SecretVersion::FIRST.get() {
                    return Err(EvolveError::SecretVersionOutOfOrder);
                }
                evolved.0.secret_stored = Some(true);
                evolved.0.secret_ref = Some(e.secret_ref.clone());
                evolved.0.secret_version = Some(e.secret_version);
            }
            Case::VaultItemSecretReplaced(e) => {
                require(ItemLifecycle::Active)?;
                if !kind.holds_secret() {
                    return Err(wrong_kind());
                }
                let follows = evolved
                    .secret_version()
                    .is_some_and(|version| version.next().is_ok_and(|next| next.get() == e.secret_version));
                if !follows {
                    return Err(EvolveError::SecretVersionOutOfOrder);
                }
                evolved.0.secret_ref = Some(e.secret_ref.clone());
                evolved.0.secret_version = Some(e.secret_version);
            }
            Case::PaymentCardTokenized(e) => {
                require(ItemLifecycle::Reserved)?;
                if kind != ItemKind::PaymentCard {
                    return Err(wrong_kind());
                }
                if evolved.card_stage().is_some() {
                    return Err(EvolveError::CardOutOfOrder);
                }
                evolved.0.card_stage = Some(EnumValue::from(CardStage::Tokenized.to_proto_enum()));
                evolved.0.processor_token_ref = Some(e.processor_token_ref.clone());
                evolved.0.capture_ref = None;
                evolved.0.last_four = Some(e.last_four.clone());
                evolved.0.expiry = MessageField::some(req!(e.expiry, "expiry").clone());
            }
            Case::PaymentCardVerified(e) => {
                require(ItemLifecycle::Reserved)?;
                if evolved.card_stage() != Some(CardStage::Tokenized) {
                    return Err(EvolveError::CardOutOfOrder);
                }
                if evolved.0.processor_token_ref.as_deref() != Some(e.processor_token_ref.as_str()) {
                    return Err(EvolveError::ForeignToken);
                }
                evolved.0.card_stage = Some(EnumValue::from(CardStage::Verified.to_proto_enum()));
            }
            Case::PaymentCardRejected(_) => {
                require(ItemLifecycle::Reserved)?;
                if evolved.card_stage() != Some(CardStage::Tokenized) {
                    return Err(EvolveError::CardOutOfOrder);
                }
                evolved.0.card_stage = Some(EnumValue::from(CardStage::Rejected.to_proto_enum()));
            }
            Case::PaymentCardEffectDispatched(e) => {
                let effect = CardEffect::try_from(&e.effect).map_err(|_| EvolveError::MissingField("effect"))?;
                if DispatchId::parse(e.dispatch_id.as_str()).is_err() {
                    return Err(EvolveError::MissingField("dispatch_id"));
                }
                if !evolved.effect_due(effect) || evolved.claims_of(effect).checked_add(1) != Some(e.claim_number) {
                    return Err(EvolveError::ClaimOutOfOrder);
                }
                evolved.0.claim_effect = Some(effect.to_proto());
                evolved.0.claim_number = Some(e.claim_number);
                evolved.0.claim_dispatch_id = Some(e.dispatch_id.clone());
            }
            Case::PaymentCardReplacementRequested(e) => {
                require(ItemLifecycle::Active)?;
                if kind != ItemKind::PaymentCard {
                    return Err(wrong_kind());
                }
                if evolved.replacement_pending()
                    || evolved.replacement_number().checked_add(1) != Some(e.replacement_number)
                {
                    return Err(EvolveError::ReplacementOutOfOrder);
                }
                evolved.0.replacement_number = Some(e.replacement_number);
                evolved.0.replacement_capture_ref = Some(e.capture_ref.clone());
                evolved.0.last_replacement_failure = None;
                clear_claim(&mut evolved.0);
            }
            Case::PaymentCardReplacementTokenized(e) => {
                if !matches!(lifecycle, ItemLifecycle::Active | ItemLifecycle::Disabled) {
                    return Err(wrong_lifecycle());
                }
                if evolved.0.replacement_capture_ref.is_none() || e.replacement_number != evolved.replacement_number() {
                    return Err(EvolveError::ReplacementOutOfOrder);
                }
                // The new token is held, not used: the card in use stays as it was
                // until the processor approves the new one.
                evolved.0.replacement_capture_ref = None;
                evolved.0.replacement_token_ref = Some(e.processor_token_ref.clone());
                evolved.0.replacement_last_four = Some(e.last_four.clone());
                evolved.0.replacement_expiry = MessageField::some(req!(e.expiry, "expiry").clone());
                clear_claim(&mut evolved.0);
            }
            Case::PaymentCardReplacementVerified(e) => {
                if !matches!(lifecycle, ItemLifecycle::Active | ItemLifecycle::Disabled) {
                    return Err(wrong_lifecycle());
                }
                if evolved.0.replacement_token_ref.as_deref() != Some(e.processor_token_ref.as_str())
                    || e.replacement_number != evolved.replacement_number()
                {
                    return Err(EvolveError::ReplacementOutOfOrder);
                }
                // A capture of the card already held displaces nothing.
                let displaced = evolved
                    .0
                    .processor_token_ref
                    .take()
                    .filter(|token| *token != e.processor_token_ref);
                evolved.0.replaced_token_ref = displaced;
                evolved.0.processor_token_ref = Some(e.processor_token_ref.clone());
                evolved.0.last_four = evolved.0.replacement_last_four.take();
                evolved.0.expiry = std::mem::take(&mut evolved.0.replacement_expiry);
                evolved.0.replacement_token_ref = None;
                evolved.0.last_replacement_failure = None;
                clear_claim(&mut evolved.0);
            }
            Case::PaymentCardReplacementFailed(e) => {
                if !matches!(lifecycle, ItemLifecycle::Active | ItemLifecycle::Disabled) {
                    return Err(wrong_lifecycle());
                }
                let capture_pending = evolved.0.replacement_capture_ref.is_some();
                let token_pending = evolved.0.replacement_token_ref.is_some();
                if !(capture_pending || token_pending) || e.replacement_number != evolved.replacement_number() {
                    return Err(EvolveError::ReplacementOutOfOrder);
                }
                evolved.0.replacement_capture_ref = None;
                // A token the processor declined is forgotten like a displaced one,
                // unless it is the token already in use.
                if let Some(declined) = evolved.0.replacement_token_ref.take() {
                    if evolved.0.processor_token_ref.as_deref() != Some(declined.as_str()) {
                        evolved.0.replaced_token_ref = Some(declined);
                    }
                    evolved.0.replacement_last_four = None;
                    evolved.0.replacement_expiry = MessageField::none();
                }
                evolved.0.last_replacement_failure = Some(e.reason);
                clear_claim(&mut evolved.0);
            }
            Case::PaymentCardReplacementCompleted(e) => {
                if !matches!(lifecycle, ItemLifecycle::Active | ItemLifecycle::Disabled) {
                    return Err(wrong_lifecycle());
                }
                if evolved.0.replaced_token_ref.is_none() || e.replacement_number != evolved.replacement_number() {
                    return Err(EvolveError::ReplacementOutOfOrder);
                }
                evolved.0.replaced_token_ref = None;
                clear_claim(&mut evolved.0);
            }
            Case::VaultItemActivated(_) => {
                require(ItemLifecycle::Reserved)?;
                evolved.0.lifecycle = Some(EnumValue::from(ItemLifecycle::Active.to_proto_enum()));
            }
            Case::VaultItemHintRevised(e) => {
                if !matches!(lifecycle, ItemLifecycle::Active | ItemLifecycle::Disabled) {
                    return Err(wrong_lifecycle());
                }
                evolved.0.usage_hint = e.usage_hint.clone();
            }
            Case::VaultItemDisabled(_) => {
                require(ItemLifecycle::Active)?;
                evolved.0.lifecycle = Some(EnumValue::from(ItemLifecycle::Disabled.to_proto_enum()));
            }
            Case::VaultItemEnabled(_) => {
                require(ItemLifecycle::Disabled)?;
                evolved.0.lifecycle = Some(EnumValue::from(ItemLifecycle::Active.to_proto_enum()));
            }
            Case::VaultItemWriteAborted(_) => {
                require(ItemLifecycle::Reserved)?;
                evolved.0.lifecycle = Some(EnumValue::from(ItemLifecycle::WriteAborted.to_proto_enum()));
            }
            Case::VaultItemDestructionScheduled(_) => {
                if !matches!(lifecycle, ItemLifecycle::Disabled | ItemLifecycle::WriteAborted) {
                    return Err(wrong_lifecycle());
                }
                if evolved.replacement_pending() {
                    return Err(EvolveError::ReplacementOutOfOrder);
                }
                evolved.0.lifecycle = Some(EnumValue::from(ItemLifecycle::DestructionScheduled.to_proto_enum()));
            }
            Case::VaultItemDestroyed(_) => {
                require(ItemLifecycle::DestructionScheduled)?;
                evolved.0.lifecycle = Some(EnumValue::from(ItemLifecycle::Destroyed.to_proto_enum()));
                evolved.0.secret_stored = Some(false);
                evolved.0.secret_ref = None;
                evolved.0.processor_token_ref = None;
            }
            Case::LoginReserved(_)
            | Case::PaymentCardReserved(_)
            | Case::ContactReserved(_)
            | Case::EnvironmentSecretReserved(_) => return Err(EvolveError::AlreadyReserved),
        }
        evolved.validate_changes(kind)?;
        Ok(evolved)
    }
}

/// The item an event belongs to, for routing events of many items into rows.
pub fn event_item_id(event: &v1alpha1::VaultItemEvent) -> Option<&types::ItemId> {
    match event.event.as_ref()? {
        Case::LoginReserved(e) => e.item_id.as_option(),
        Case::PaymentCardReserved(e) => e.item_id.as_option(),
        Case::ContactReserved(e) => e.item_id.as_option(),
        Case::EnvironmentSecretReserved(e) => e.item_id.as_option(),
        Case::VaultItemSecretStored(e) => e.item_id.as_option(),
        Case::VaultItemSecretReplaced(e) => e.item_id.as_option(),
        Case::PaymentCardTokenized(e) => e.item_id.as_option(),
        Case::PaymentCardVerified(e) => e.item_id.as_option(),
        Case::PaymentCardRejected(e) => e.item_id.as_option(),
        Case::PaymentCardEffectDispatched(e) => e.item_id.as_option(),
        Case::PaymentCardReplacementRequested(e) => e.item_id.as_option(),
        Case::PaymentCardReplacementTokenized(e) => e.item_id.as_option(),
        Case::PaymentCardReplacementVerified(e) => e.item_id.as_option(),
        Case::PaymentCardReplacementFailed(e) => e.item_id.as_option(),
        Case::PaymentCardReplacementCompleted(e) => e.item_id.as_option(),
        Case::VaultItemActivated(e) => e.item_id.as_option(),
        Case::VaultItemHintRevised(e) => e.item_id.as_option(),
        Case::VaultItemDisabled(e) => e.item_id.as_option(),
        Case::VaultItemEnabled(e) => e.item_id.as_option(),
        Case::VaultItemWriteAborted(e) => e.item_id.as_option(),
        Case::VaultItemDestructionScheduled(e) => e.item_id.as_option(),
        Case::VaultItemDestroyed(e) => e.item_id.as_option(),
    }
}
