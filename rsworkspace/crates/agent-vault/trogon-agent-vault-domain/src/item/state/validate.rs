use super::{CardStage, ItemLifecycle, ItemState};
use crate::StateInvariantError as Error;
use crate::domain::{
    CardEffect, CardExpiry, DispatchId, ItemKind, Label, LastFour, ProcessorTokenRef, ProfileId, SecretRef, UsageHint,
    VariableName, Websites,
};

impl ItemState {
    /// Check the identity and reservation metadata once, on restore or reserve.
    pub(super) fn validate(&self) -> Result<(), Error> {
        self.item_id().ok_or(Error("item_id"))?;
        self.vault_id().ok_or(Error("vault_id"))?;
        self.project_id().ok_or(Error("project_id"))?;
        let kind = self.kind().ok_or(Error("item_kind"))?;
        if kind == ItemKind::EnvironmentSecret {
            let name = self.0.variable_name.as_deref().ok_or(Error("variable_name"))?;
            VariableName::parse(name).map_err(|_| Error("variable_name"))?;
            if self.0.profile_id.is_set() {
                return Err(Error("profile_id"));
            }
            if let Some(label) = self.0.label.as_deref() {
                Label::parse(label).map_err(|_| Error("label"))?;
            }
        } else {
            let profile = self.0.profile_id.as_option().ok_or(Error("profile_id"))?;
            ProfileId::try_from(profile).map_err(|_| Error("profile_id"))?;
            if self.0.variable_name.is_some() || self.0.label.is_some() {
                return Err(Error("environment secret metadata"));
            }
        }
        if kind == ItemKind::Login {
            Websites::parse(&self.0.websites).map_err(|_| Error("websites"))?;
        } else if !self.0.websites.is_empty() {
            return Err(Error("websites"));
        }
        self.validate_changes(kind)
    }

    /// Also check the mutable fields after each transition. The final
    /// destruction event removes references but keeps historical metadata.
    pub(super) fn validate_changes(&self, kind: ItemKind) -> Result<(), Error> {
        let lifecycle = self.lifecycle().ok_or(Error("lifecycle"))?;
        if let Some(hint) = self.0.usage_hint.as_deref() {
            UsageHint::parse(hint).map_err(|_| Error("usage_hint"))?;
        }
        let destroyed = lifecycle == ItemLifecycle::Destroyed;
        let usable = matches!(lifecycle, ItemLifecycle::Active | ItemLifecycle::Disabled);
        if let Some(reference) = self.0.secret_ref.as_deref() {
            SecretRef::parse(reference).map_err(|_| Error("secret_ref"))?;
        }
        if self.0.secret_version.is_some() && (!kind.holds_secret() || self.secret_version().is_none()) {
            return Err(Error("secret_version"));
        }
        if self.secret_stored() != self.0.secret_ref.is_some()
            || self.secret_stored() != (self.0.secret_version.is_some() && !destroyed)
            || (usable && kind.holds_secret() && !self.secret_stored())
        {
            return Err(Error("secret_stored"));
        }
        if kind != ItemKind::PaymentCard {
            if self.0.card_stage.is_some()
                || self.0.capture_ref.is_some()
                || self.0.processor_token_ref.is_some()
                || self.0.last_four.is_some()
                || self.0.expiry.is_set()
                || self.0.claim_effect.is_some()
                || self.0.claim_number.is_some()
                || self.0.claim_dispatch_id.is_some()
                || self.0.replacement_number.is_some()
                || self.replacement_pending()
                || self.0.replacement_last_four.is_some()
                || self.0.replacement_expiry.is_set()
                || self.0.last_replacement_failure.is_some()
            {
                return Err(Error("payment card metadata"));
            }
            return Ok(());
        }

        let stage = self.card_stage();
        if self.0.card_stage.is_some() != stage.is_some() || (usable && stage != Some(CardStage::Verified)) {
            return Err(Error("card_stage"));
        }
        if self.0.capture_ref.is_some() && (self.capture_ref().is_none() || stage.is_some()) {
            return Err(Error("capture_ref"));
        }
        if self.0.processor_token_ref.is_some() != (stage.is_some() && !destroyed) {
            return Err(Error("processor_token_ref"));
        }
        if let Some(token) = self.0.processor_token_ref.as_deref() {
            ProcessorTokenRef::parse(token).map_err(|_| Error("processor_token_ref"))?;
        }
        if self.0.last_four.is_some() != stage.is_some() || self.0.expiry.is_set() != stage.is_some() {
            return Err(Error("card details"));
        }
        if let Some(last_four) = self.0.last_four.as_deref() {
            LastFour::parse(last_four).map_err(|_| Error("last_four"))?;
        }
        if let Some(expiry) = self.0.expiry.as_option() {
            CardExpiry::try_from(expiry).map_err(|_| Error("expiry"))?;
        }
        match (
            &self.0.claim_effect,
            self.0.claim_number,
            self.0.claim_dispatch_id.as_deref(),
        ) {
            (None, None, None) => {}
            (Some(effect), Some(1..), Some(dispatch)) => {
                CardEffect::try_from(effect).map_err(|_| Error("claim_effect"))?;
                DispatchId::parse(dispatch).map_err(|_| Error("claim_dispatch_id"))?;
            }
            _ => return Err(Error("card claim")),
        }
        self.validate_replacement(usable)
    }

    fn validate_replacement(&self, usable: bool) -> Result<(), Error> {
        let capture = self.0.replacement_capture_ref.is_some();
        let token = self.0.replacement_token_ref.is_some();
        let displaced = self.0.replaced_token_ref.is_some();
        let failed = self.0.last_replacement_failure.is_some();
        if self.0.replacement_number == Some(0)
            || ((self.replacement_pending() || failed) && self.0.replacement_number.is_none())
            || (self.replacement_pending() && !usable)
            || (capture && (token || displaced || failed))
            || (token && (displaced || failed))
        {
            return Err(Error("replacement"));
        }
        if capture != self.replacement_capture_ref().is_some()
            || token != self.replacement_token_ref().is_some()
            || displaced != self.replaced_token_ref().is_some()
            || failed != self.last_replacement_failure().is_some()
            || token != self.0.replacement_last_four.is_some()
            || token != self.0.replacement_expiry.is_set()
            || token != self.replacement_last_four().is_some()
        {
            return Err(Error("replacement details"));
        }
        if let Some(expiry) = self.0.replacement_expiry.as_option() {
            CardExpiry::try_from(expiry).map_err(|_| Error("replacement_expiry"))?;
        }
        Ok(())
    }
}
