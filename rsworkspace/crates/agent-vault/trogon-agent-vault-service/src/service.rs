//! The application service: every command flow, with its compensation.
//!
//! The service is generic over the event store, in-memory in tests and
//! JetStream in production, and holds the other seams as `Arc<dyn Port>`.
//! Owner-facing commands run under the caller's principal; the internal steps
//! a processor would take (record a secret write, release an admission,
//! complete a destruction) run under the service principal.

use std::sync::{Arc, Mutex, MutexGuard};

use trogon_agent_vault_domain::attempt::RequestVaultItemUse;
use trogon_agent_vault_domain::domain::{
    AgentId, AttemptId, CaptureRef, CardEffect, Currency, GrantId, IdempotencyKey, ItemId, ItemKind, Label, Money,
    Origin, PrincipalId, ProfileId, ProjectId, SecretRef, SecretVersion, SecretWriteFailure, SessionId, UsageHint,
    VariableName, VaultId, Websites,
};
use trogon_agent_vault_domain::evidence::{AdmissionEvidence, GrantEvidence, UseEvidence};
use trogon_agent_vault_domain::grant::{GrantState, GrantVaultUse, RevokeVaultUseGrant};
use trogon_agent_vault_domain::item::{
    ActivateVaultItem, AddContact, AddEnvironmentSecret, AddLogin, AddPaymentCard, ClaimPaymentCardEffect,
    CompleteVaultItemDestruction, DestroyVaultItem, DisableVaultItem, EnableVaultItem, ItemLifecycle, ItemState,
    ReplacePaymentCard, ReplaceVaultItemSecret, ReviseVaultItemHint, SecretWrite, StoreVaultItemSecret,
};
use trogon_agent_vault_domain::vault::{
    Admission, AdmitVaultItem, CloseAgentVault, Closer, OpenAgentVault, ReleaseVaultItem, VaultState,
};
use trogon_decider_runtime::CommandPrincipal;
use trogon_identity_types::{PrincipalId as IdentityPrincipalId, PrincipalKind};
use uuid::Uuid;

use crate::claims::{ClaimBook, ClaimStep};
use crate::error::ServiceError;
use crate::plaintext::{CaptureHandle, Plaintext};
use crate::ports::{PaymentProcessor, PortError, Profile, ProfileStore, ProjectAdministration, VaultSecretStore};
use crate::projection::Projection;
use crate::request;
use crate::store::{self, Attempt, Grant, Item, Vault, VaultStore, replay};
use crate::tail::{JetStreamTail, ProjectionTail};

/// The id the service acts under for its own steps.
const SERVICE_PRINCIPAL: &str = "agent-vault-service";

/// The ports the service reaches outside itself through.
#[derive(Clone)]
pub struct Ports {
    pub secrets: Arc<dyn VaultSecretStore>,
    pub profiles: Arc<dyn ProfileStore>,
    pub admins: Arc<dyn ProjectAdministration>,
}

pub(crate) struct Inner<S> {
    pub store: S,
    pub ports: Ports,
    pub projection: Mutex<Projection>,
    /// When set, the projection follows the events stream and the service
    /// does not fold its own appends.
    pub tail: Option<Box<dyn ProjectionTail>>,
    /// Which calls this instance holds, and how long others have held theirs.
    pub claims: Mutex<ClaimBook>,
}

pub struct AgentVaultService<S>(pub(crate) Arc<Inner<S>>);

impl<S> Clone for AgentVaultService<S> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

/// What a use request asks of the page beyond the item: the origin it may act
/// on and whether the worker submits the form after filling it.
#[derive(Debug, Clone, Copy, Default)]
pub struct UseScope<'a> {
    pub origin: Option<&'a str>,
    pub submit: bool,
}

pub(crate) fn invalid(error: impl std::fmt::Display) -> ServiceError {
    ServiceError::InvalidRequest(error.to_string())
}

pub(crate) fn port_error(error: PortError) -> ServiceError {
    match error {
        PortError::Unavailable(text) => ServiceError::Storage(text),
        PortError::Rejected(text) => ServiceError::refused_code("PORT_REJECTED", text),
    }
}

fn nonblank(field: &str, value: &str) -> Result<(), ServiceError> {
    if value.trim().is_empty() {
        return Err(invalid(format!("{field} is empty")));
    }
    Ok(())
}

fn hint(raw: Option<String>) -> Result<Option<UsageHint>, ServiceError> {
    raw.filter(|text| !text.trim().is_empty())
        .map(|text| UsageHint::parse(text).map_err(invalid))
        .transpose()
}

pub(crate) fn parse_vault(raw: &str) -> Result<VaultId, ServiceError> {
    VaultId::parse(raw).map_err(invalid)
}

pub(crate) fn parse_item(raw: &str) -> Result<ItemId, ServiceError> {
    ItemId::parse(raw).map_err(invalid)
}

pub(crate) fn parse_attempt(raw: &str) -> Result<AttemptId, ServiceError> {
    AttemptId::parse(raw).map_err(invalid)
}

pub(crate) fn domain_principal(principal: &CommandPrincipal) -> Result<PrincipalId, ServiceError> {
    PrincipalId::parse(principal.id().as_str()).map_err(invalid)
}

impl<S: VaultStore> AgentVaultService<S> {
    pub fn new(store: S, ports: Ports) -> Self {
        Self(Arc::new(Inner {
            store,
            ports,
            projection: Mutex::new(Projection::default()),
            tail: None,
            claims: Mutex::new(ClaimBook::new()),
        }))
    }

    /// A service whose read side is the events stream itself: it catches up
    /// from the first event on start and again before every read and every
    /// processor pass, so it needs no memory of what it wrote and can run in
    /// several processes at once.
    pub fn following(store: S, ports: Ports, events: async_nats::jetstream::stream::Stream) -> Self {
        Self(Arc::new(Inner {
            store,
            ports,
            projection: Mutex::new(Projection::default()),
            tail: Some(Box::new(JetStreamTail::new(events))),
            claims: Mutex::new(ClaimBook::new()),
        }))
    }

    /// Like [`Self::following`], and the projection is saved to `projection`
    /// every `every` applied events, so a restart resumes from the saved
    /// checkpoint instead of the first event.
    pub fn following_with_snapshots(
        store: S,
        ports: Ports,
        events: async_nats::jetstream::stream::Stream,
        projection: async_nats::jetstream::kv::Store,
        every: usize,
    ) -> Self {
        Self(Arc::new(Inner {
            store,
            ports,
            projection: Mutex::new(Projection::default()),
            tail: Some(Box::new(JetStreamTail::new(events).with_snapshots(projection, every))),
            claims: Mutex::new(ClaimBook::new()),
        }))
    }

    /// Applies every event appended since the last call, from any process. A
    /// no-op for a service that folds its own appends.
    pub async fn refresh(&self) -> Result<usize, ServiceError> {
        match &self.0.tail {
            Some(tail) => tail.refresh(&self.0.projection).await,
            None => Ok(0),
        }
    }

    /// Names this instance and sets how long a claim held by another one may
    /// go without an outcome before this one takes the call over.
    pub fn set_claim_policy(
        &self,
        instance: trogon_agent_vault_domain::domain::DispatchId,
        timeout: std::time::Duration,
    ) {
        self.0
            .claims
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .configure(instance, timeout);
    }

    /// Appends this instance's claim on `attempt_id`, having seen
    /// `claims_seen` claims. The processors do this before an outward call;
    /// it is public so a test can stand in for a second instance.
    pub async fn claim_attempt(&self, attempt_id: &AttemptId, claims_seen: u32) -> Result<(), ServiceError> {
        let service = self.service_principal()?;
        let claim = trogon_agent_vault_domain::attempt::ClaimVaultUseAttempt {
            attempt_id: attempt_id.clone(),
            dispatch_id: self.claim_instance(),
            claims_seen,
        };
        store::run(&self.0.store, &claim, &service, None).await.map(|_| ())
    }

    pub(crate) fn claim_instance(&self) -> trogon_agent_vault_domain::domain::DispatchId {
        self.claims().instance()
    }

    pub(crate) fn claim_step(
        &self,
        key: &str,
        current: u32,
        holder: Option<&trogon_agent_vault_domain::domain::DispatchId>,
    ) -> ClaimStep {
        self.claims().step(key, current, holder)
    }

    pub(crate) fn claim_settled(&self, key: &str) {
        self.claims().settled(key);
    }

    fn claims(&self) -> MutexGuard<'_, ClaimBook> {
        self.0.claims.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn ports(&self) -> &Ports {
        &self.0.ports
    }

    pub(crate) fn projection(&self) -> MutexGuard<'_, Projection> {
        self.0
            .projection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn service_principal(&self) -> Result<CommandPrincipal, ServiceError> {
        let id = IdentityPrincipalId::new(SERVICE_PRINCIPAL).map_err(|e| ServiceError::Internal(e.to_string()))?;
        Ok(CommandPrincipal::new(PrincipalKind::Service, id))
    }

    pub async fn vault_state(&self, vault_id: &VaultId) -> Result<VaultState, ServiceError> {
        replay::<Vault, _>(&self.0.store, vault_id).await
    }

    pub async fn item_state(&self, item_id: &ItemId) -> Result<ItemState, ServiceError> {
        replay::<Item, _>(&self.0.store, item_id).await
    }

    pub async fn grant_state(&self, grant_id: &GrantId) -> Result<GrantState, ServiceError> {
        replay::<Grant, _>(&self.0.store, grant_id).await
    }

    pub async fn attempt_state(
        &self,
        attempt_id: &AttemptId,
    ) -> Result<trogon_agent_vault_domain::attempt::AttemptState, ServiceError> {
        replay::<Attempt, _>(&self.0.store, attempt_id).await
    }

    pub(crate) fn fold(
        &self,
        apply: impl FnOnce(&mut Projection, i64) -> Result<(), trogon_agent_vault_domain::read_models::ReadModelError>,
    ) -> Result<(), ServiceError> {
        if self.0.tail.is_some() {
            return Ok(());
        }
        // Without a tail there is no store record time, so the fold time stands in.
        let at = chrono::Utc::now().timestamp_millis();
        apply(&mut self.projection(), at).map_err(|e| ServiceError::Internal(e.to_string()))
    }

    /// Runs `$command` against its stream and folds the events it appended into
    /// the read models.
    pub(crate) async fn run_vault<C>(
        &self,
        vault_id: &VaultId,
        command: &C,
        principal: &CommandPrincipal,
    ) -> Result<(), ServiceError>
    where
        C: trogon_decider::Decider<
                StreamId = VaultId,
                State = VaultState,
                Event = trogonai_proto::agent_vault::v1alpha1::AgentVaultEvent,
            > + crate::authorization::VaultCommand
            + Sync,
        C::DecideError: crate::error::Refusal,
        crate::authorization::VaultAuthorizer: trogon_decider_runtime::CommandAuthorizer<C>,
    {
        let result = store::run(&self.0.store, command, principal, None).await?;
        let events = result.events.into_vec();
        self.fold(|p, at| p.apply_vault(vault_id.as_str(), &events, at))
    }

    pub(crate) async fn run_item<C>(&self, command: &C, principal: &CommandPrincipal) -> Result<(), ServiceError>
    where
        C: trogon_decider::Decider<
                StreamId = ItemId,
                State = ItemState,
                Event = trogonai_proto::agent_vault::v1alpha1::VaultItemEvent,
            > + crate::authorization::VaultCommand
            + Sync,
        C::DecideError: crate::error::Refusal,
        crate::authorization::VaultAuthorizer: trogon_decider_runtime::CommandAuthorizer<C>,
    {
        let result = store::run(&self.0.store, command, principal, None).await?;
        let events = result.events.into_vec();
        self.fold(|p, at| p.apply_items(&events, at))
    }

    /// Opens the owner's vault in `project_id` and returns its id.
    pub async fn open_vault(&self, caller: &CommandPrincipal, project_id: &str) -> Result<VaultId, ServiceError> {
        let owner = domain_principal(caller)?;
        let project = ProjectId::parse(project_id).map_err(invalid)?;
        let command = OpenAgentVault::new(project, owner);
        let vault_id = command.vault_id().clone();
        self.run_vault(&vault_id, &command, caller).await?;
        Ok(vault_id)
    }

    /// The vault must exist and be owned by `caller`.
    async fn owned_vault(
        &self,
        caller: &CommandPrincipal,
        vault_id: &VaultId,
    ) -> Result<(PrincipalId, VaultState), ServiceError> {
        let owner = domain_principal(caller)?;
        let vault = self.vault_state(vault_id).await?;
        if !vault.exists() {
            return Err(ServiceError::refused_code(
                "VAULT_NOT_FOUND",
                "the vault does not exist",
            ));
        }
        if !vault.is_owned_by(&owner) {
            return Err(ServiceError::refused_code(
                "NOT_VAULT_OWNER",
                "the caller does not own the vault",
            ));
        }
        Ok((owner, vault))
    }

    /// The vault and item must belong together and the vault to `caller`.
    async fn owned_item(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
        item_id: &str,
    ) -> Result<(VaultId, ItemId, PrincipalId, VaultState, ItemState), ServiceError> {
        let vault_id = parse_vault(vault_id)?;
        let item_id = parse_item(item_id)?;
        let (owner, vault) = self.owned_vault(caller, &vault_id).await?;
        let item = self.item_state(&item_id).await?;
        if !vault.admits(&item_id) || item.vault_id().as_ref() != Some(&vault_id) {
            return Err(ServiceError::refused_code(
                "ITEM_NOT_IN_VAULT",
                "the item is not in the vault",
            ));
        }
        Ok((vault_id, item_id, owner, vault, item))
    }

    /// Admits a new item, the first half of every add.
    async fn admit(
        &self,
        caller: &CommandPrincipal,
        vault_id: &VaultId,
        admission: Admission,
    ) -> Result<(ItemId, AdmissionEvidence), ServiceError> {
        let owner = domain_principal(caller)?;
        let item_id = ItemId::from_uuid(Uuid::now_v7()).map_err(|e| ServiceError::Internal(e.to_string()))?;
        let command = AdmitVaultItem {
            vault_id: vault_id.clone(),
            owner,
            item_id: item_id.clone(),
            admission,
        };
        self.run_vault(vault_id, &command, caller).await?;
        let vault = self.vault_state(vault_id).await?;
        let evidence = AdmissionEvidence::from_vault(&vault, &item_id).map_err(|e| ServiceError::from(&e))?;
        Ok((item_id, evidence))
    }

    /// Undoes an admission whose item never reached its stream.
    async fn abandon_admission(&self, vault_id: &VaultId, item_id: &ItemId, profile: Option<&ProfileId>) {
        if let Some(profile_id) = profile
            && let Err(error) = self.0.ports.profiles.delete(profile_id).await
        {
            tracing::warn!(item_id = %item_id, %error, "could not delete the profile of an abandoned add");
        }
        if let Err(error) = self.release(vault_id, item_id).await {
            tracing::warn!(item_id = %item_id, %error, "could not release the admission of an abandoned add");
        }
    }

    pub(crate) async fn release(&self, vault_id: &VaultId, item_id: &ItemId) -> Result<(), ServiceError> {
        let vault = self.vault_state(vault_id).await?;
        if !vault.admits(item_id) {
            return Ok(());
        }
        let service = self.service_principal()?;
        let command = ReleaseVaultItem {
            vault_id: vault_id.clone(),
            item_id: item_id.clone(),
        };
        match self.run_vault(vault_id, &command, &service).await {
            Err(error) if error.is_refusal("ITEM_NOT_ADMITTED") => Ok(()),
            other => other,
        }
    }

    pub async fn add_login(&self, caller: &CommandPrincipal, input: request::AddLogin) -> Result<ItemId, ServiceError> {
        nonblank("username", &input.username)?;
        if input.password.is_empty() {
            return Err(invalid("password is empty"));
        }
        let vault_id = parse_vault(&input.vault_id)?;
        let websites = Websites::parse(input.websites).map_err(invalid)?;
        let usage_hint = hint(input.usage_hint)?;
        let (item_id, evidence) = self.admit(caller, &vault_id, Admission::Login).await?;
        let profile_id = ProfileId::parse(item_id.as_str()).map_err(invalid)?;
        let profile = Profile::Login {
            username: input.username,
            display_label: input.display_label,
        };
        if let Err(error) = self.0.ports.profiles.put(&profile_id, profile).await {
            self.abandon_admission(&vault_id, &item_id, None).await;
            return Err(port_error(error));
        }
        let command = AddLogin {
            evidence,
            profile_id: profile_id.clone(),
            websites,
            usage_hint,
        };
        if let Err(error) = self.run_item(&command, caller).await {
            self.abandon_admission(&vault_id, &item_id, Some(&profile_id)).await;
            return Err(error);
        }
        self.store_first_secret(&vault_id, &item_id, &input.password).await?;
        Ok(item_id)
    }

    pub async fn add_environment_secret(
        &self,
        caller: &CommandPrincipal,
        input: request::AddEnvironmentSecret,
    ) -> Result<ItemId, ServiceError> {
        if input.value.is_empty() {
            return Err(invalid("value is empty"));
        }
        let vault_id = parse_vault(&input.vault_id)?;
        let name = VariableName::parse(input.variable_name).map_err(invalid)?;
        let label = input
            .label
            .filter(|text| !text.trim().is_empty())
            .map(|text| Label::parse(text).map_err(invalid))
            .transpose()?;
        let usage_hint = hint(input.usage_hint)?;
        let (item_id, evidence) = self
            .admit(caller, &vault_id, Admission::EnvironmentSecret(name))
            .await?;
        let command = AddEnvironmentSecret {
            evidence,
            label,
            usage_hint,
        };
        if let Err(error) = self.run_item(&command, caller).await {
            self.abandon_admission(&vault_id, &item_id, None).await;
            return Err(error);
        }
        self.store_first_secret(&vault_id, &item_id, &input.value).await?;
        Ok(item_id)
    }

    pub async fn add_contact(
        &self,
        caller: &CommandPrincipal,
        input: request::AddContact,
    ) -> Result<ItemId, ServiceError> {
        let vault_id = parse_vault(&input.vault_id)?;
        let usage_hint = hint(input.usage_hint)?;
        let (item_id, evidence) = self.admit(caller, &vault_id, Admission::Contact).await?;
        let profile_id = ProfileId::parse(item_id.as_str()).map_err(invalid)?;
        let profile = Profile::Contact {
            display_label: input.display_label,
            full_name: input.full_name,
            email: input.email,
            phone: input.phone,
            address: input.address,
        };
        if let Err(error) = self.0.ports.profiles.put(&profile_id, profile).await {
            self.abandon_admission(&vault_id, &item_id, None).await;
            return Err(port_error(error));
        }
        let command = AddContact {
            evidence,
            profile_id: profile_id.clone(),
            usage_hint,
        };
        if let Err(error) = self.run_item(&command, caller).await {
            self.abandon_admission(&vault_id, &item_id, Some(&profile_id)).await;
            return Err(error);
        }
        Ok(item_id)
    }

    /// Reserves a card. The processor tokenizes and verifies it, then activates
    /// it; nothing but the capture handle crosses this call.
    pub async fn add_payment_card(
        &self,
        caller: &CommandPrincipal,
        input: request::AddPaymentCard,
    ) -> Result<ItemId, ServiceError> {
        let vault_id = parse_vault(&input.vault_id)?;
        let usage_hint = hint(input.usage_hint)?;
        let (item_id, evidence) = self.admit(caller, &vault_id, Admission::PaymentCard).await?;
        let profile_id = ProfileId::parse(item_id.as_str()).map_err(invalid)?;
        let profile = Profile::PaymentCard {
            nickname: input.nickname,
            cardholder_name: input.cardholder_name,
            billing_address: input.billing_address,
        };
        if let Err(error) = self.0.ports.profiles.put(&profile_id, profile).await {
            self.abandon_admission(&vault_id, &item_id, None).await;
            return Err(port_error(error));
        }
        let capture_ref = match CaptureRef::parse(input.capture_handle.as_str()) {
            Ok(capture_ref) => capture_ref,
            Err(error) => {
                self.abandon_admission(&vault_id, &item_id, Some(&profile_id)).await;
                return Err(invalid(error));
            }
        };
        let command = AddPaymentCard {
            evidence,
            profile_id: profile_id.clone(),
            usage_hint,
            capture_ref: Some(capture_ref),
        };
        if let Err(error) = self.run_item(&command, caller).await {
            self.abandon_admission(&vault_id, &item_id, Some(&profile_id)).await;
            return Err(error);
        }
        Ok(item_id)
    }

    /// Writes the first version of a secret and activates the item. When the
    /// Secret Store refuses, the write is abandoned and the item destroyed and
    /// released, so nothing of the failed add is left.
    async fn store_first_secret(
        &self,
        vault_id: &VaultId,
        item_id: &ItemId,
        value: &Plaintext,
    ) -> Result<(), ServiceError> {
        let service = self.service_principal()?;
        match self.0.ports.secrets.write_new(item_id, value).await {
            Ok((secret_ref, _version)) => {
                let record = StoreVaultItemSecret {
                    item_id: item_id.clone(),
                    write: SecretWrite::Stored {
                        secret_ref: secret_ref.clone(),
                    },
                };
                if let Err(error) = self.run_item(&record, &service).await {
                    if let Err(destroy) = self.0.ports.secrets.destroy(&secret_ref).await {
                        tracing::warn!(item_id = %item_id, error = %destroy, "could not destroy an unrecorded secret");
                    }
                    return Err(error);
                }
                self.activate(item_id).await
            }
            Err(error) => {
                let failure = match error {
                    PortError::Unavailable(_) => SecretWriteFailure::Unavailable,
                    PortError::Rejected(_) => SecretWriteFailure::Rejected,
                };
                let record = StoreVaultItemSecret {
                    item_id: item_id.clone(),
                    write: SecretWrite::Failed(failure),
                };
                self.run_item(&record, &service).await?;
                let destroy = DestroyVaultItem {
                    item_id: item_id.clone(),
                };
                self.run_item(&destroy, &service).await?;
                self.finish_destruction(vault_id, item_id, None).await?;
                Err(port_error(error))
            }
        }
    }

    /// Activates an item; an item already active is not an error.
    pub(crate) async fn activate(&self, item_id: &ItemId) -> Result<(), ServiceError> {
        let service = self.service_principal()?;
        match self
            .run_item(
                &ActivateVaultItem {
                    item_id: item_id.clone(),
                },
                &service,
            )
            .await
        {
            Err(error) if error.is_refusal("ITEM_WRONG_LIFECYCLE") => Ok(()),
            other => other,
        }
    }

    pub async fn replace_secret(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
        item_id: &str,
        value: &Plaintext,
    ) -> Result<(), ServiceError> {
        if value.is_empty() {
            return Err(invalid("value is empty"));
        }
        let (_, item_id, _, _, item) = self.owned_item(caller, vault_id, item_id).await?;
        let kind = item
            .kind()
            .ok_or_else(|| ServiceError::Internal("item has no kind".into()))?;
        if !kind.holds_secret() {
            return Err(ServiceError::refused_code(
                "ITEM_WRONG_KIND",
                "the item holds no secret",
            ));
        }
        let secret_ref = item
            .secret_ref
            .as_deref()
            .ok_or_else(|| ServiceError::refused_code("SECRET_NOT_STORED", "the item has no stored secret"))
            .and_then(|raw| SecretRef::parse(raw).map_err(invalid))?;
        let current = item
            .secret_version()
            .ok_or_else(|| ServiceError::refused_code("SECRET_NOT_STORED", "the item has no stored secret"))?;
        let version: SecretVersion = self
            .0
            .ports
            .secrets
            .write_version(&secret_ref, current, value)
            .await
            .map_err(port_error)?;
        let service = self.service_principal()?;
        self.run_item(
            &ReplaceVaultItemSecret {
                item_id,
                secret_ref,
                version,
            },
            &service,
        )
        .await
    }

    pub async fn revise_hint(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
        item_id: &str,
        usage_hint: Option<String>,
    ) -> Result<(), ServiceError> {
        let usage_hint = hint(usage_hint)?;
        let (_, item_id, ..) = self.owned_item(caller, vault_id, item_id).await?;
        self.run_item(&ReviseVaultItemHint { item_id, usage_hint }, caller)
            .await
    }

    pub async fn disable_item(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
        item_id: &str,
    ) -> Result<(), ServiceError> {
        let (_, item_id, ..) = self.owned_item(caller, vault_id, item_id).await?;
        self.run_item(&DisableVaultItem { item_id }, caller).await
    }

    /// Starts replacing the card in use with a new capture. The card in use
    /// stays usable until the processor tokenizes the new one.
    pub async fn replace_payment_card(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
        item_id: &str,
        capture_handle: &CaptureHandle,
    ) -> Result<(), ServiceError> {
        let (_, item_id, ..) = self.owned_item(caller, vault_id, item_id).await?;
        let capture_ref = CaptureRef::parse(capture_handle.as_str()).map_err(invalid)?;
        self.run_item(&ReplacePaymentCard { item_id, capture_ref }, caller)
            .await
    }

    pub async fn enable_item(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
        item_id: &str,
    ) -> Result<(), ServiceError> {
        let (_, item_id, ..) = self.owned_item(caller, vault_id, item_id).await?;
        self.run_item(&EnableVaultItem { item_id }, caller).await
    }

    /// Schedules destruction, then finishes it unless the item holds a card
    /// token, which only the destruction processor may forget.
    pub async fn destroy_item(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
        item_id: &str,
    ) -> Result<(), ServiceError> {
        let (vault_id, item_id, ..) = self.owned_item(caller, vault_id, item_id).await?;
        self.run_item(
            &DestroyVaultItem {
                item_id: item_id.clone(),
            },
            caller,
        )
        .await?;
        self.finish_destruction(&vault_id, &item_id, None).await
    }

    /// Destroys what the item left outside the event store, records it, and
    /// releases the item from its vault. Every step checks first, so a repeat
    /// after a crash does the rest and nothing twice.
    /// Claims `effect` for this instance, true when it may make the call.
    /// False means another instance holds it, or won the claim just now.
    pub(crate) async fn claim_effect(&self, item_id: &ItemId, effect: CardEffect) -> Result<bool, ServiceError> {
        let item = self.item_state(item_id).await?;
        // A replacement's claims are its own: each numbered replacement starts
        // over, as the stream's claim count does.
        let key = match effect {
            CardEffect::ReplaceTokenize | CardEffect::ReplaceVerify | CardEffect::ReplaceForget => {
                format!("item:{item_id}:{}:{}", effect.as_str(), item.replacement_number())
            }
            _ => format!("item:{item_id}:{}", effect.as_str()),
        };
        let holder = item.claim_holder(effect);
        let seen = match self.claim_step(&key, item.claims_of(effect), holder.as_ref()) {
            ClaimStep::Mine => return Ok(true),
            ClaimStep::Wait => return Ok(false),
            ClaimStep::Claim { seen } => seen,
        };
        let service = self.service_principal()?;
        let claim = ClaimPaymentCardEffect {
            item_id: item_id.clone(),
            effect,
            dispatch_id: self.claim_instance(),
            claims_seen: seen,
        };
        match self.run_item(&claim, &service).await {
            Ok(()) => Ok(true),
            Err(error) if error.is_refusal("CARD_EFFECT_CLAIM_MOVED") || error.is_refusal("CARD_EFFECT_NOT_DUE") => {
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn finish_destruction(
        &self,
        vault_id: &VaultId,
        item_id: &ItemId,
        payments: Option<&dyn PaymentProcessor>,
    ) -> Result<(), ServiceError> {
        let service = self.service_principal()?;
        let item = self.item_state(item_id).await?;
        match item.lifecycle() {
            Some(ItemLifecycle::DestructionScheduled) => {
                if item.kind() == Some(ItemKind::PaymentCard) {
                    let Some(payments) = payments else {
                        return Ok(());
                    };
                    if let Some(token) = item
                        .processor_token_ref
                        .as_deref()
                        .and_then(|raw| trogon_agent_vault_domain::domain::ProcessorTokenRef::parse(raw).ok())
                    {
                        if !self.claim_effect(item_id, CardEffect::Forget).await? {
                            return Ok(());
                        }
                        let key = IdempotencyKey::for_card_effect(item_id, CardEffect::Forget);
                        payments.forget(&token, &key).await.map_err(port_error)?;
                    }
                }
                if let Some(secret_ref) = item.secret_ref.as_deref().and_then(|raw| SecretRef::parse(raw).ok()) {
                    self.0.ports.secrets.destroy(&secret_ref).await.map_err(port_error)?;
                }
                self.run_item(
                    &CompleteVaultItemDestruction {
                        item_id: item_id.clone(),
                    },
                    &service,
                )
                .await?;
            }
            Some(ItemLifecycle::Destroyed) => {}
            _ => return Ok(()),
        }
        self.release(vault_id, item_id).await?;
        if let Some(profile_id) = item.profile_id.as_option().and_then(|id| ProfileId::try_from(id).ok()) {
            self.0.ports.profiles.delete(&profile_id).await.map_err(port_error)?;
        }
        Ok(())
    }

    pub async fn grant_use(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
        item_id: &str,
        agent_id: &str,
    ) -> Result<GrantId, ServiceError> {
        let agent = AgentId::parse(agent_id).map_err(invalid)?;
        let (vault_id, _, owner, vault, item) = self.owned_item(caller, vault_id, item_id).await?;
        let evidence = GrantEvidence::from_streams(&vault, &item, &owner).map_err(|e| ServiceError::from(&e))?;
        let use_kind = evidence.kind().use_kind();
        let command = GrantVaultUse::new(evidence, agent, use_kind);
        let grant_id = command.grant_id().clone();
        let result = store::run(&self.0.store, &command, caller, None).await?;
        let events = result.events.into_vec();
        self.fold(|p, at| p.apply_grants(vault_id.as_str(), &events, at))?;
        Ok(grant_id)
    }

    /// The owner or a project administrator revokes.
    pub async fn revoke_grant(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
        grant_id: &str,
    ) -> Result<(), ServiceError> {
        let vault_id = parse_vault(vault_id)?;
        let grant_id = GrantId::parse(grant_id).map_err(invalid)?;
        let who = domain_principal(caller)?;
        let vault = self.vault_state(&vault_id).await?;
        if !vault.exists() {
            return Err(ServiceError::refused_code(
                "VAULT_NOT_FOUND",
                "the vault does not exist",
            ));
        }
        self.require_owner_or_administrator(&vault, &who).await?;
        let grant = self.grant_state(&grant_id).await?;
        if grant.vault_id().as_ref() != Some(&vault_id) {
            return Err(ServiceError::refused_code(
                "GRANT_NOT_LIVE",
                "the grant is not live in this vault",
            ));
        }
        let result = store::run(&self.0.store, &RevokeVaultUseGrant { grant_id }, caller, None).await?;
        let events = result.events.into_vec();
        self.fold(|p, at| p.apply_grants(vault_id.as_str(), &events, at))
    }

    async fn require_owner_or_administrator(
        &self,
        vault: &VaultState,
        who: &PrincipalId,
    ) -> Result<bool, ServiceError> {
        if vault.is_owned_by(who) {
            return Ok(true);
        }
        let project = vault
            .project_id()
            .ok_or_else(|| ServiceError::Internal("vault has no project".into()))?;
        if self
            .0
            .ports
            .admins
            .is_administrator(&project, who)
            .await
            .map_err(port_error)?
        {
            return Ok(false);
        }
        Err(ServiceError::refused_code(
            "NOT_VAULT_OWNER",
            "only the owner or a project administrator may do this",
        ))
    }

    pub async fn close_vault(&self, caller: &CommandPrincipal, vault_id: &str) -> Result<(), ServiceError> {
        let vault_id = parse_vault(vault_id)?;
        let who = domain_principal(caller)?;
        let vault = self.vault_state(&vault_id).await?;
        if !vault.exists() {
            return Err(ServiceError::refused_code(
                "VAULT_NOT_FOUND",
                "the vault does not exist",
            ));
        }
        let closer = if self.require_owner_or_administrator(&vault, &who).await? {
            Closer::Owner(who)
        } else {
            Closer::ProjectAdministrator(who)
        };
        self.run_vault(
            &vault_id,
            &CloseAgentVault {
                vault_id: vault_id.clone(),
                closer,
            },
            caller,
        )
        .await
    }

    /// An agent asks to use an item it was granted. For a card the charge
    /// amount is parked beside the attempt for the card processor.
    pub async fn request_use(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
        item_id: &str,
        session_id: &str,
        amount: Option<request::ChargeAmount>,
    ) -> Result<AttemptId, ServiceError> {
        self.request_use_on(caller, vault_id, item_id, session_id, amount, UseScope::default())
            .await
    }

    /// [`Self::request_use`] naming the page origin the use may act on: required
    /// for a contact fill, optional for a login (it must be the login's own
    /// origin), refused for any other use.
    pub async fn request_use_on(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
        item_id: &str,
        session_id: &str,
        amount: Option<request::ChargeAmount>,
        scope: UseScope<'_>,
    ) -> Result<AttemptId, ServiceError> {
        if caller.kind() != trogon_decider_runtime::PrincipalKind::Agent {
            return Err(ServiceError::Denied("only an agent may request a use".into()));
        }
        let vault_id = parse_vault(vault_id)?;
        let item_id = parse_item(item_id)?;
        let session = SessionId::parse(session_id).map_err(invalid)?;
        let agent = AgentId::parse(caller.id().as_str()).map_err(invalid)?;
        let vault = self.vault_state(&vault_id).await?;
        let item = self.item_state(&item_id).await?;
        if !vault.admits(&item_id) || item.vault_id().as_ref() != Some(&vault_id) {
            return Err(ServiceError::refused_code(
                "ITEM_NOT_IN_VAULT",
                "the item is not in the vault",
            ));
        }
        let kind = item
            .kind()
            .ok_or_else(|| ServiceError::Internal("item has no kind".into()))?;
        let use_kind = kind.use_kind();
        let grant = self.grant_state(&GrantId::for_use(&item_id, &agent, use_kind)).await?;
        let evidence =
            UseEvidence::from_streams(&vault, &grant, &item, &agent, use_kind).map_err(|e| ServiceError::from(&e))?;
        let charge = match (kind, amount) {
            (ItemKind::PaymentCard, Some(amount)) => {
                let currency = Currency::parse(amount.currency).map_err(invalid)?;
                Some(Money::new(amount.amount_minor, currency).map_err(invalid)?)
            }
            (ItemKind::PaymentCard, None) => return Err(invalid("a card charge needs an amount")),
            _ => None,
        };
        let origin = scope.origin.map(Origin::parse).transpose().map_err(invalid)?;
        let attempt_id = AttemptId::from_uuid(Uuid::now_v7()).map_err(|e| ServiceError::Internal(e.to_string()))?;
        let command = RequestVaultItemUse {
            attempt_id: attempt_id.clone(),
            evidence,
            session_id: session,
            charge,
            origin,
            submit: scope.submit,
        };
        let result = store::run(&self.0.store, &command, caller, None).await?;
        let events = result.events.into_vec();
        self.fold(|p, at| p.apply_attempts(vault_id.as_str(), agent.as_str(), &events, at))?;
        Ok(attempt_id)
    }
}
