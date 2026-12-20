//! Queries over the projection, joined with the profile store at read time.
//!
//! A reply is built from read-model rows and profile fields only. The rows are
//! folded from events that never held a secret value, a secret reference, a
//! processor token, a PAN or a CVV, and the profile store holds none of them
//! either, so none can reach a reply.

use trogon_agent_vault_domain::domain::{ItemKind, PrincipalId, ProfileId, UseKind};
use trogon_agent_vault_domain::read_models::{AttemptOutcome, GrantRow, ItemCounts, ItemRow, UseDetail};
use trogon_decider_runtime::CommandPrincipal;
use trogon_identity_types::PrincipalKind;
use trogonai_proto::agent_vault::service_v1alpha1 as wire;

use crate::error::ServiceError;
use crate::ports::Profile;
use crate::service::{
    AgentVaultService, domain_principal, invalid, parse_attempt, parse_item, parse_vault, port_error,
};
use crate::store::VaultStore;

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
        item_id: row.item_id.clone(),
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
            view.contact_address = address;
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

fn grant_view(row: GrantRow) -> wire::GrantView {
    wire::GrantView {
        grant_id: row.grant_id,
        item_id: row.item_id,
        agent_id: row.agent_id,
        use_kind: row.use_kind.as_str().to_owned(),
        live: row.live,
    }
}

impl<S: VaultStore> AgentVaultService<S> {
    /// A person reads their own vault, or one they administer; the service
    /// reads any. An agent reads no vault.
    async fn authorize_read(&self, caller: &CommandPrincipal, vault_id: &str) -> Result<(), ServiceError> {
        self.refresh().await?;
        match caller.kind() {
            PrincipalKind::Service => Ok(()),
            PrincipalKind::Person => {
                let who: PrincipalId = domain_principal(caller)?;
                let vault = self.vault_state(&parse_vault(vault_id)?).await?;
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
        self.authorize_read(caller, vault_id).await?;
        let projection = self.projection();
        let views = projection
            .vault(vault_id)
            .ok_or_else(|| ServiceError::NotFound("vault".into()))?;
        Ok(wire::VaultSummaryView {
            vault_id: vault_id.to_owned(),
            open: views.summary.is_open(),
            counts: counts_view(views.summary.counts()).into(),
        })
    }

    pub async fn list_items(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
        kind: &str,
        search: &str,
    ) -> Result<wire::ItemListView, ServiceError> {
        self.authorize_read(caller, vault_id).await?;
        let kind = kind_filter(kind)?;
        let (rows, counts) = {
            let projection = self.projection();
            let views = projection
                .vault(vault_id)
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
        Ok(item_view(row, profile))
    }

    pub async fn get_item(
        &self,
        caller: &CommandPrincipal,
        vault_id: &str,
        item_id: &str,
    ) -> Result<wire::ItemView, ServiceError> {
        self.authorize_read(caller, vault_id).await?;
        let item_id = parse_item(item_id)?;
        let row = {
            let projection = self.projection();
            let in_vault = projection.item_vault(item_id.as_str()).is_some_and(|v| v == vault_id);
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
        self.authorize_read(caller, vault_id).await?;
        let projection = self.projection();
        let views = projection
            .vault(vault_id)
            .ok_or_else(|| ServiceError::NotFound("vault".into()))?;
        let rows = if item_id.trim().is_empty() {
            views.grants.rows()
        } else {
            views.grants.for_item(item_id)
        };
        Ok(wire::GrantListView {
            grants: rows.into_iter().map(grant_view).collect(),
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
            _ => self.authorize_read(caller, &vault_id).await?,
        }
        let projection = self.projection();
        let entry = projection
            .attempt(attempt_id.as_str())
            .ok_or_else(|| ServiceError::NotFound("attempt".into()))?;
        let mut view = wire::AttemptView {
            attempt_id: attempt_id.to_string(),
            use_kind: entry
                .view
                .use_kind()
                .map(UseKind::as_str)
                .unwrap_or_default()
                .to_owned(),
            status: "started".to_owned(),
            ..Default::default()
        };
        match entry.view.outcome() {
            Some(AttemptOutcome::Pending) | None => {}
            Some(AttemptOutcome::Failed(reason)) => {
                view.status = "failed".to_owned();
                view.failure_reason = Some(reason.as_str().to_owned());
            }
            Some(AttemptOutcome::Succeeded(detail)) => {
                view.status = "succeeded".to_owned();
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
        Ok(view)
    }
}
