use std::ops::Deref;

use buffa::{EnumValue, MessageField};
use trogon_decider::{Evolve, StateSnapshot};
use trogonai_proto::agent_vault::{VaultItemEventCase, state_v1alpha1 as state, types_v1alpha1 as types, v1alpha1};

use crate::domain::{
    CaptureRef, CardEffect, DispatchId, ItemId, ItemKind, ProcessorTokenRef, ProjectId, SecretVersion, VaultId,
};

/// Where an item is in its life (ADR#0116 and the event model's section 10).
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

impl From<state::VaultItemState> for ItemState {
    fn from(value: state::VaultItemState) -> Self {
        Self(value)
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
}

impl Evolve<v1alpha1::VaultItemEvent> for ItemState {
    type Error = EvolveError;

    fn evolve(self, event: &v1alpha1::VaultItemEvent) -> Result<Self, Self::Error> {
        evolve(self.0, event).map(Self)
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

pub fn evolve(
    mut state: state::VaultItemState,
    event: &v1alpha1::VaultItemEvent,
) -> Result<state::VaultItemState, EvolveError> {
    use VaultItemEventCase as Case;

    let case = event.event.as_ref().ok_or(EvolveError::MissingEvent)?;
    match case {
        Case::LoginReserved(e) => {
            reserve(
                &mut state,
                req!(e.item_id, "item_id"),
                req!(e.vault_id, "vault_id"),
                req!(e.project_id, "project_id"),
                ItemKind::Login,
            )?;
            state.profile_id = MessageField::some(req!(e.profile_id, "profile_id").clone());
            state.websites = e.websites.clone();
            state.usage_hint = e.usage_hint.clone();
            return Ok(state);
        }
        Case::PaymentCardReserved(e) => {
            reserve(
                &mut state,
                req!(e.item_id, "item_id"),
                req!(e.vault_id, "vault_id"),
                req!(e.project_id, "project_id"),
                ItemKind::PaymentCard,
            )?;
            state.profile_id = MessageField::some(req!(e.profile_id, "profile_id").clone());
            state.usage_hint = e.usage_hint.clone();
            state.capture_ref = e.capture_ref.clone();
            return Ok(state);
        }
        Case::ContactReserved(e) => {
            reserve(
                &mut state,
                req!(e.item_id, "item_id"),
                req!(e.vault_id, "vault_id"),
                req!(e.project_id, "project_id"),
                ItemKind::Contact,
            )?;
            state.profile_id = MessageField::some(req!(e.profile_id, "profile_id").clone());
            state.usage_hint = e.usage_hint.clone();
            return Ok(state);
        }
        Case::EnvironmentSecretReserved(e) => {
            reserve(
                &mut state,
                req!(e.item_id, "item_id"),
                req!(e.vault_id, "vault_id"),
                req!(e.project_id, "project_id"),
                ItemKind::EnvironmentSecret,
            )?;
            state.variable_name = Some(e.variable_name.clone());
            state.label = e.label.clone();
            state.usage_hint = e.usage_hint.clone();
            return Ok(state);
        }
        _ => {}
    }

    let current = ItemState(state.clone());
    let lifecycle = current.lifecycle().ok_or(EvolveError::NotReserved)?;
    let kind = current.kind().ok_or(EvolveError::NotReserved)?;
    let named = match case {
        Case::VaultItemSecretStored(e) => &e.item_id,
        Case::VaultItemSecretReplaced(e) => &e.item_id,
        Case::PaymentCardTokenized(e) => &e.item_id,
        Case::PaymentCardVerified(e) => &e.item_id,
        Case::PaymentCardRejected(e) => &e.item_id,
        Case::PaymentCardEffectDispatched(e) => &e.item_id,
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
    if req!(named, "item_id") != req!(state.item_id, "item_id") {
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
            if current.secret_stored() {
                return Err(EvolveError::SecretAlreadyStored);
            }
            state.secret_stored = Some(true);
            state.secret_ref = Some(e.secret_ref.clone());
            state.secret_version = Some(e.secret_version);
        }
        Case::VaultItemSecretReplaced(e) => {
            require(ItemLifecycle::Active)?;
            if !kind.holds_secret() {
                return Err(wrong_kind());
            }
            let follows = current
                .secret_version()
                .is_some_and(|version| version.next().is_ok_and(|next| next.get() == e.secret_version));
            if !follows {
                return Err(EvolveError::SecretVersionOutOfOrder);
            }
            state.secret_ref = Some(e.secret_ref.clone());
            state.secret_version = Some(e.secret_version);
        }
        Case::PaymentCardTokenized(e) => {
            require(ItemLifecycle::Reserved)?;
            if kind != ItemKind::PaymentCard {
                return Err(wrong_kind());
            }
            if current.card_stage().is_some() {
                return Err(EvolveError::CardOutOfOrder);
            }
            state.card_stage = Some(EnumValue::from(CardStage::Tokenized.to_proto_enum()));
            state.processor_token_ref = Some(e.processor_token_ref.clone());
            state.capture_ref = None;
            state.last_four = Some(e.last_four.clone());
            state.expiry = MessageField::some(req!(e.expiry, "expiry").clone());
        }
        Case::PaymentCardVerified(e) => {
            require(ItemLifecycle::Reserved)?;
            if current.card_stage() != Some(CardStage::Tokenized) {
                return Err(EvolveError::CardOutOfOrder);
            }
            if state.processor_token_ref.as_deref() != Some(e.processor_token_ref.as_str()) {
                return Err(EvolveError::ForeignToken);
            }
            state.card_stage = Some(EnumValue::from(CardStage::Verified.to_proto_enum()));
        }
        Case::PaymentCardRejected(_) => {
            require(ItemLifecycle::Reserved)?;
            if current.card_stage() != Some(CardStage::Tokenized) {
                return Err(EvolveError::CardOutOfOrder);
            }
            state.card_stage = Some(EnumValue::from(CardStage::Rejected.to_proto_enum()));
        }
        Case::PaymentCardEffectDispatched(e) => {
            let effect = CardEffect::try_from(&e.effect).map_err(|_| EvolveError::MissingField("effect"))?;
            if DispatchId::parse(e.dispatch_id.as_str()).is_err() {
                return Err(EvolveError::MissingField("dispatch_id"));
            }
            if !current.effect_due(effect) || e.claim_number != current.claims_of(effect).wrapping_add(1) {
                return Err(EvolveError::ClaimOutOfOrder);
            }
            state.claim_effect = Some(effect.to_proto());
            state.claim_number = Some(e.claim_number);
            state.claim_dispatch_id = Some(e.dispatch_id.clone());
        }
        Case::VaultItemActivated(_) => {
            require(ItemLifecycle::Reserved)?;
            state.lifecycle = Some(EnumValue::from(ItemLifecycle::Active.to_proto_enum()));
        }
        Case::VaultItemHintRevised(e) => {
            if !matches!(lifecycle, ItemLifecycle::Active | ItemLifecycle::Disabled) {
                return Err(wrong_lifecycle());
            }
            state.usage_hint = e.usage_hint.clone();
        }
        Case::VaultItemDisabled(_) => {
            require(ItemLifecycle::Active)?;
            state.lifecycle = Some(EnumValue::from(ItemLifecycle::Disabled.to_proto_enum()));
        }
        Case::VaultItemEnabled(_) => {
            require(ItemLifecycle::Disabled)?;
            state.lifecycle = Some(EnumValue::from(ItemLifecycle::Active.to_proto_enum()));
        }
        Case::VaultItemWriteAborted(_) => {
            require(ItemLifecycle::Reserved)?;
            state.lifecycle = Some(EnumValue::from(ItemLifecycle::WriteAborted.to_proto_enum()));
        }
        Case::VaultItemDestructionScheduled(_) => {
            if !matches!(lifecycle, ItemLifecycle::Disabled | ItemLifecycle::WriteAborted) {
                return Err(wrong_lifecycle());
            }
            state.lifecycle = Some(EnumValue::from(ItemLifecycle::DestructionScheduled.to_proto_enum()));
        }
        Case::VaultItemDestroyed(_) => {
            require(ItemLifecycle::DestructionScheduled)?;
            state.lifecycle = Some(EnumValue::from(ItemLifecycle::Destroyed.to_proto_enum()));
            state.secret_stored = Some(false);
            state.secret_ref = None;
            state.processor_token_ref = None;
        }
        Case::LoginReserved(_)
        | Case::PaymentCardReserved(_)
        | Case::ContactReserved(_)
        | Case::EnvironmentSecretReserved(_) => return Err(EvolveError::AlreadyReserved),
    }
    Ok(state)
}

/// The item an event belongs to, for routing events of many items into rows.
pub fn event_item_id(event: &v1alpha1::VaultItemEvent) -> Option<&types::ItemId> {
    use VaultItemEventCase as Case;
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
        Case::VaultItemActivated(e) => e.item_id.as_option(),
        Case::VaultItemHintRevised(e) => e.item_id.as_option(),
        Case::VaultItemDisabled(e) => e.item_id.as_option(),
        Case::VaultItemEnabled(e) => e.item_id.as_option(),
        Case::VaultItemWriteAborted(e) => e.item_id.as_option(),
        Case::VaultItemDestructionScheduled(e) => e.item_id.as_option(),
        Case::VaultItemDestroyed(e) => e.item_id.as_option(),
    }
}
