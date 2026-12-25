//! Queries over the projection, joined with the profile store at read time.
//!
//! A reply is built from read-model rows and profile fields only. The rows are
//! folded from events that never held a secret value, a secret reference, a
//! processor token, a PAN or a CVV, and the profile store holds none of them
//! either, so none can reach a reply.

use std::time::{Duration, UNIX_EPOCH};

use buffa::MessageField;
use buffa_types::google::protobuf::Timestamp;
use trogon_agent_vault_domain::domain::{ItemKind, PrincipalId, ProfileId, ProjectId, UseKind, VaultId};
use trogon_agent_vault_domain::read_models::{
    AttemptOutcome, GrantRow, ItemCounts, ItemRow, ReplacementStatus, UseDetail,
};
use trogon_decider_runtime::CommandPrincipal;
use trogon_identity_types::PrincipalKind;
use trogonai_proto::agent_vault::service_v1alpha1 as wire;

use crate::error::ServiceError;
use crate::ports::Profile;
use crate::projection::{AttemptEntry, GrantStamp};
use crate::service::{
    AgentVaultService, domain_principal, invalid, parse_attempt, parse_item, parse_vault, port_error,
};
use crate::store::VaultStore;

/// Milliseconds since the Unix epoch as a wire timestamp; unset when the
/// projection has no time for the fact.
fn stamp(millis: i64) -> MessageField<Timestamp, buffa::Inline<Timestamp>> {
    match u64::try_from(millis) {
        Ok(millis) if millis > 0 => MessageField::some(Timestamp::from(UNIX_EPOCH + Duration::from_millis(millis))),
        _ => MessageField::none(),
    }
}

use crate::constants::{DEFAULT_HISTORY_PAGE, MAX_HISTORY_PAGE};

fn counts_view(counts: ItemCounts) -> wire::ItemCountsView {
    let n = |value: usize| u32::try_from(value).unwrap_or(u32::MAX);
    wire::ItemCountsView {
        all: n(counts.all),
        logins: n(counts.logins),
        payment_cards: n(counts.payment_cards),
        contacts: n(counts.contacts),
        environment_secrets: n(counts.environment_secrets),
    }
}

fn object_item_id(raw: &str) -> String {
    raw.to_owned()
}

fn object_grant_id(raw: &str) -> String {
    raw.to_owned()
}

fn object_attempt_id(raw: &str) -> String {
    raw.to_owned()
}

fn kind_filter(raw: &str) -> Result<Option<ItemKind>, ServiceError> {
    Ok(match raw.trim() {
        "" => None,
        "login" => Some(ItemKind::Login),
        "payment_card" => Some(ItemKind::PaymentCard),
        "contact" => Some(ItemKind::Contact),
        "environment_secret" => Some(ItemKind::EnvironmentSecret),
        other => return Err(invalid(format!("unknown item kind '{other}'"))),
    })
}

fn item_view(row: &ItemRow, profile: Option<Profile>) -> wire::ItemView {
    let mut view = wire::ItemView {
        item_id: object_item_id(&row.item_id),
        kind: row.kind.as_str().to_owned(),
        lifecycle: row.lifecycle.as_str().to_owned(),
        display_label: row.label.clone(),
        usage_hint: row.usage_hint.clone(),
        websites: row.websites.clone(),
        variable_name: row.variable_name.clone(),
        last_four: row.last_four.clone(),
        expiry_month: row.expiry.map(|(month, _)| month),
        expiry_year: row.expiry.map(|(_, year)| year),
        secret_version: row.secret_version,
        ..Default::default()
    };
    match row.replacement_status() {
        ReplacementStatus::None => {}
        ReplacementStatus::InProgress => view.replacement_status = Some("in_progress".to_owned()),
        ReplacementStatus::Failed(reason) => {
            view.replacement_status = Some("failed".to_owned());
            view.replacement_failure = Some(reason.as_str().to_owned());
        }
    }
    match profile {
        Some(Profile::Login {
            username,
            display_label,
        }) => {
            view.username = Some(username);
            view.display_label = display_label.or(view.display_label);
        }
        Some(Profile::PaymentCard {
            nickname,
            cardholder_name,
            billing_address,
        }) => {
            view.card_nickname = nickname;
            view.cardholder_name = cardholder_name;
            view.billing_address = billing_address;
        }
        Some(Profile::Contact {
            display_label,
            full_name,
            email,
            phone,
            address,
        }) => {
            view.display_label = display_label.or(view.display_label);
            view.contact_full_name = full_name;
            view.contact_email = email;
            view.contact_phone = phone;
            view.contact_postal_address = address.as_ref().map(crate::address::to_wire).into();
        }
        None => {}
    }
    view
}

fn searchable(view: &wire::ItemView) -> String {
    let mut text = String::new();
    for part in [
        Some(&view.kind),
        view.display_label.as_ref(),
        view.usage_hint.as_ref(),
        view.username.as_ref(),
        view.variable_name.as_ref(),
        view.last_four.as_ref(),
        view.card_nickname.as_ref(),
        view.contact_full_name.as_ref(),
        view.contact_email.as_ref(),
    ]
    .into_iter()
    .flatten()
    .chain(view.websites.iter())
    {
        text.push_str(part);
        text.push('\n');
    }
    text.to_lowercase()
}

fn grant_view(row: GrantRow, stamps: Option<GrantStamp>) -> wire::GrantView {
    wire::GrantView {
        grant_id: object_grant_id(&row.grant_id),
        item_id: object_item_id(&row.item_id),
        agent_id: row.agent_id,
        use_kind: row.use_kind.as_str().to_owned(),
        live: row.live,
        granted_at: stamps.map_or_else(MessageField::none, |s| stamp(s.granted_at)),
        revoked_at: stamps.and_then(|s| s.revoked_at).map_or_else(MessageField::none, stamp),
    }
}

fn attempt_view(attempt_id: &str, entry: &AttemptEntry) -> wire::AttemptView {
    let mut view = wire::AttemptView {
        attempt_id: object_attempt_id(attempt_id),
        use_kind: entry
            .view
            .use_kind()
            .map(UseKind::as_str)
            .unwrap_or_default()
            .to_owned(),
        status: "started".to_owned(),
        item_id: entry.view.item_id().as_deref().map(object_item_id),
        origin: entry.view.origin(),
        submit: entry.view.submit().then_some(true),
        agent_id: Some(entry.agent_id.clone()),
        started_at: stamp(entry.started_at),
        ..Default::default()
    };
    match entry.view.outcome() {
        Some(AttemptOutcome::Pending) | None => {}
        Some(AttemptOutcome::Failed(reason)) => {
            view.status = "failed".to_owned();
            view.failure_reason = Some(reason.as_str().to_owned());
            view.finished_at = stamp(entry.updated_at);
        }
        Some(AttemptOutcome::Succeeded(detail)) => {
            view.status = "succeeded".to_owned();
            view.finished_at = stamp(entry.updated_at);
            match detail {
                UseDetail::LoginSignedIn { website } => view.website = Some(website),
                UseDetail::EnvironmentBound {
                    variable_name,
                    lease_id,
                } => {
                    view.variable_name = Some(variable_name);
                    view.lease_id = Some(lease_id);
                }
                UseDetail::ContactFilled => {}
                UseDetail::CardCharged {
                    charge_ref,
                    amount_minor,
                    currency,
                } => {
                    view.charge_ref = Some(charge_ref);
                    view.amount_minor = Some(amount_minor);
                    view.currency = Some(currency);
                }
            }
        }
    }
    view
}

impl<S: VaultStore> AgentVaultService<S> {
    /// A person reads their own vault, or one they administer; the service
    /// reads any. An agent reads no vault.
    async fn authorize_read(&self, caller: &CommandPrincipal, vault_id: &VaultId) -> Result<(), ServiceError> {
        self.refresh().await?;
        match caller.kind() {
            PrincipalKind::Service => Ok(()),
            PrincipalKind::Person => {
                let who: PrincipalId = domain_principal(caller)?;
                let vault = self.vault_state(vault_id).await?;
                if !vault.exists() {
                    return Err(ServiceError::NotFound("vault".into()));
                }
                if vault.is_owned_by(&who) {
                    return Ok(());
                }
                let project = vault
                    .project_id()
                    .ok_or_else(|| ServiceError::Internal("vault has no project".into()))?;
                if self
                    .ports()
                    .admins
                    .is_administrator(&project, &who)
                    .await
                    .map_err(port_error)?
                {
                    return Ok(());
                }
                Err(ServiceError::Denied("the vault belongs to someone else".into()))
            }
            _ => Err(ServiceError::Denied("this caller may not read a vault".into())),
        }
    }

    pub async fn vault_summary(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
    ) -> Result<wire::VaultSummaryView, ServiceError> {
        let vault_id = parse_vault(vault_id)?;
        self.vault_summary_for_id(caller, vault_id).await
    }

    async fn vault_summary_for_id(
        &self,
        caller: &CommandPrincipal,
        vault_id: VaultId,
    ) -> Result<wire::VaultSummaryView, ServiceError> {
        self.authorize_read(caller, &vault_id).await?;
        let projection = self.projection();
        let views = projection
            .vault(vault_id.as_str())
            .ok_or_else(|| ServiceError::NotFound("vault".into()))?;
        let stamps = projection.vault_stamp(vault_id.as_str());
        Ok(wire::VaultSummaryView {
            vault_id: vault_id.to_string(),
            open: views.summary.is_open(),
            counts: counts_view(views.summary.counts()).into(),
            created_at: stamps.map_or_else(MessageField::none, |s| stamp(s.created_at)),
            updated_at: stamps.map_or_else(MessageField::none, |s| stamp(s.updated_at)),
        })
    }

    pub async fn list_items(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
        kind: &str,
        search: &str,
    ) -> Result<wire::ItemListView, ServiceError> {
        let vault_id = parse_vault(vault_id)?;
        self.authorize_read(caller, &vault_id).await?;
        let kind = kind_filter(kind)?;
        let (rows, counts) = {
            let projection = self.projection();
            let views = projection
                .vault(vault_id.as_str())
                .ok_or_else(|| ServiceError::NotFound("vault".into()))?;
            (views.items.rows(), views.items.counts())
        };
        let needle = search.trim().to_lowercase();
        let mut items = Vec::new();
        for row in rows.iter().filter(|row| kind.is_none_or(|kind| row.kind == kind)) {
            let view = self.joined(row).await?;
            if needle.is_empty() || searchable(&view).contains(&needle) {
                items.push(view);
            }
        }
        Ok(wire::ItemListView {
            counts: counts_view(counts).into(),
            items,
        })
    }

    async fn joined(&self, row: &ItemRow) -> Result<wire::ItemView, ServiceError> {
        let profile = match row.profile_id.as_deref().and_then(|raw| ProfileId::parse(raw).ok()) {
            Some(id) => self.ports().profiles.get(&id).await.map_err(port_error)?,
            None => None,
        };
        let mut view = item_view(row, profile);
        if let Some(stamps) = self.projection().item_stamp(&row.item_id) {
            view.created_at = stamp(stamps.created_at);
            view.updated_at = stamp(stamps.updated_at);
        }
        Ok(view)
    }

    pub async fn get_item(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
        item_id: &str,
    ) -> Result<wire::ItemView, ServiceError> {
        let vault_id = parse_vault(vault_id)?;
        self.authorize_read(caller, &vault_id).await?;
        let item_id = parse_item(item_id)?;
        let row = {
            let projection = self.projection();
            let in_vault = projection
                .item_vault(item_id.as_str())
                .is_some_and(|v| v == vault_id.as_str());
            in_vault.then(|| projection.item_row(item_id.as_str())).flatten()
        };
        let row = row.ok_or_else(|| ServiceError::NotFound("item".into()))?;
        self.joined(&row).await
    }

    pub async fn list_grants(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
        item_id: &str,
    ) -> Result<wire::GrantListView, ServiceError> {
        let vault_id = parse_vault(vault_id)?;
        self.authorize_read(caller, &vault_id).await?;
        let projection = self.projection();
        let views = projection
            .vault(vault_id.as_str())
            .ok_or_else(|| ServiceError::NotFound("vault".into()))?;
        let rows = if item_id.trim().is_empty() {
            views.grants.rows()
        } else {
            views.grants.for_item(parse_item(item_id)?.as_str())
        };
        Ok(wire::GrantListView {
            grants: rows
                .into_iter()
                .map(|row| {
                    let stamps = projection.grant_stamp(&row.grant_id);
                    grant_view(row, stamps)
                })
                .collect(),
        })
    }

    /// The owner of the vault, the agent that asked, or the service may read it.
    pub async fn get_attempt(
        &self,
        caller: &CommandPrincipal,
        attempt_id: &str,
    ) -> Result<wire::AttemptView, ServiceError> {
        let attempt_id = parse_attempt(attempt_id)?;
        self.refresh().await?;
        let (vault_id, agent_id) = {
            let projection = self.projection();
            let entry = projection
                .attempt(attempt_id.as_str())
                .ok_or_else(|| ServiceError::NotFound("attempt".into()))?;
            (entry.vault_id.clone(), entry.agent_id.clone())
        };
        match caller.kind() {
            PrincipalKind::Agent if caller.id().as_str() == agent_id => {}
            PrincipalKind::Agent => return Err(ServiceError::Denied("the attempt belongs to another agent".into())),
            _ => {
                let vault_id = VaultId::parse(&vault_id).map_err(invalid)?;
                self.authorize_read(caller, &vault_id).await?;
            }
        }
        let projection = self.projection();
        let entry = projection
            .attempt(attempt_id.as_str())
            .ok_or_else(|| ServiceError::NotFound("attempt".into()))?;
        Ok(attempt_view(attempt_id.as_str(), entry))
    }

    /// The caller's own vault in `project_id`, or not-found when none is open.
    /// Only a person owns a vault.
    pub async fn my_vault(
        &self,
        caller: &CommandPrincipal,
        project_id: &str,
    ) -> Result<wire::VaultSummaryView, ServiceError> {
        if caller.kind() != PrincipalKind::Person {
            return Err(ServiceError::Denied("only a person owns a vault".into()));
        }
        let project = ProjectId::parse(project_id).map_err(invalid)?;
        let vault_id = VaultId::for_owner(&project, &domain_principal(caller)?);
        self.vault_summary_for_id(caller, vault_id).await
    }

    /// Attempts on the vault's items, oldest first. The owner, an
    /// administrator or the service sees all of them; an agent sees its own.
    pub async fn list_attempts(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
        item_id: &str,
        status: &str,
    ) -> Result<wire::AttemptListView, ServiceError> {
        let vault_id = parse_vault(vault_id)?;
        let status = match status.trim() {
            "" => None,
            "pending" | "started" => Some("started"),
            "succeeded" => Some("succeeded"),
            "failed" => Some("failed"),
            other => return Err(invalid(format!("unknown attempt status '{other}'"))),
        };
        let own_agent = match caller.kind() {
            PrincipalKind::Agent => {
                self.refresh().await?;
                Some(caller.id().as_str().to_owned())
            }
            _ => {
                self.authorize_read(caller, &vault_id).await?;
                None
            }
        };
        let item_id = item_id.trim();
        let item_id = if item_id.is_empty() {
            None
        } else {
            Some(parse_item(item_id)?.as_str().to_owned())
        };
        let projection = self.projection();
        let attempts = projection
            .attempts_of(vault_id.as_str())
            .filter(|(_, entry)| own_agent.as_deref().is_none_or(|agent| entry.agent_id == agent))
            .filter(|(_, entry)| {
                item_id
                    .as_deref()
                    .is_none_or(|item_id| entry.view.item_id().as_deref() == Some(item_id))
            })
            .map(|(id, entry)| attempt_view(id, entry))
            .filter(|view| status.is_none_or(|status| view.status == status))
            .collect();
        Ok(wire::AttemptListView { attempts })
    }

    /// The vault's facts, newest first, a page at a time.
    pub async fn list_vault_history(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
        page_size: u32,
        page_token: &str,
    ) -> Result<wire::VaultHistoryView, ServiceError> {
        let vault_id = parse_vault(vault_id)?;
        self.authorize_read(caller, &vault_id).await?;
        let size = match usize::try_from(page_size).unwrap_or(usize::MAX) {
            0 => DEFAULT_HISTORY_PAGE,
            size => size.min(MAX_HISTORY_PAGE),
        };
        let before = match page_token.trim() {
            "" => None,
            token => Some(
                token
                    .parse::<usize>()
                    .map_err(|_| invalid("the page token is not one this service issued"))?,
            ),
        };
        let projection = self.projection();
        let (page, next) = projection.history_page(vault_id.as_str(), size, before);
        Ok(wire::VaultHistoryView {
            entries: page
                .into_iter()
                .map(|(position, record)| wire::VaultHistoryEntry {
                    position: position as u64,
                    kind: record.kind.clone(),
                    stream: record.stream.clone(),
                    occurred_at: stamp(record.at),
                    item_id: record.item_id.as_deref().map(object_item_id),
                    grant_id: record.grant_id.as_deref().map(object_grant_id),
                    attempt_id: record.attempt_id.as_deref().map(object_attempt_id),
                    agent_id: record.agent_id.clone(),
                    use_kind: record.use_kind.clone(),
                    reason: record.reason.clone(),
                    origin: record.origin.clone(),
                    submit: record.submit.then_some(true),
                })
                .collect(),
            next_page_token: next.map(|position| position.to_string()),
        })
    }
}
