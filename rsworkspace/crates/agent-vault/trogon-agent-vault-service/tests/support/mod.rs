//! A service on the in-memory store, the in-memory ports and the fakes.

#![allow(dead_code, clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use trogon_agent_vault_service::fake_processors::FakeProcessors;
use trogon_agent_vault_service::memory::InMemoryPorts;
use trogon_agent_vault_service::plaintext::{CaptureHandle, Plaintext};
use trogon_agent_vault_service::processors::Processors;
use trogon_agent_vault_service::request::{AddContact, AddEnvironmentSecret, AddLogin, AddPaymentCard};
use trogon_agent_vault_service::service::AgentVaultService;
use trogon_decider_runtime::{CommandPrincipal, InMemoryStore};
use trogon_identity_types::{PrincipalId, PrincipalKind};
use trogonai_proto::agent_vault::service_v1alpha1 as proto;

pub const PROJECT: &str = "project-1";

pub struct Harness {
    pub service: AgentVaultService<InMemoryStore>,
    pub store: InMemoryStore,
    pub ports: InMemoryPorts,
    pub fakes: FakeProcessors,
    pub processors: Processors,
}

impl Harness {
    pub fn new() -> Self {
        let store = InMemoryStore::new();
        let ports = InMemoryPorts::new();
        let fakes = FakeProcessors::new();
        let processors = fakes.processors();
        Self {
            service: AgentVaultService::new(store.clone(), ports.ports()),
            store,
            ports,
            fakes,
            processors,
        }
    }

    /// A second service instance over the same store and ports, as a
    /// redelivery or a restarted process would be.
    pub fn restarted(&self) -> AgentVaultService<InMemoryStore> {
        AgentVaultService::new(self.store.clone(), self.ports.ports())
    }

    /// Runs processor passes until one finds nothing left to finish; a card
    /// needs one pass per step (tokenize, verify, activate).
    pub async fn pass(&self) {
        for _ in 0..8 {
            let report = self.service.run_processors_once(&self.processors).await;
            if report.items + report.attempts + report.swept == 0 {
                break;
            }
        }
    }

    pub async fn open(&self, owner: &CommandPrincipal) -> String {
        self.service.open_vault(owner, PROJECT).await.unwrap().to_string()
    }

    pub async fn login(&self, owner: &CommandPrincipal, vault: &str, site: &str) -> String {
        self.service
            .add_login(owner, login(vault, site, "hunter2-password"))
            .await
            .unwrap()
            .to_string()
    }

    pub async fn env(&self, owner: &CommandPrincipal, vault: &str, name: &str) -> String {
        self.service
            .add_environment_secret(owner, env(vault, name, "env-value-1"))
            .await
            .unwrap()
            .to_string()
    }

    pub async fn card(&self, owner: &CommandPrincipal, vault: &str) -> String {
        self.service
            .add_payment_card(owner, card(vault))
            .await
            .unwrap()
            .to_string()
    }

    pub async fn counts(&self, owner: &CommandPrincipal, vault: &str) -> proto::ItemCountsView {
        self.service
            .vault_summary(owner, vault)
            .await
            .unwrap()
            .counts
            .into_option()
            .unwrap_or_default()
    }
}

pub fn principal(kind: PrincipalKind, id: &str) -> CommandPrincipal {
    CommandPrincipal::new(kind, PrincipalId::new(id).unwrap())
}

pub fn person(id: &str) -> CommandPrincipal {
    principal(PrincipalKind::Person, id)
}

pub fn agent(id: &str) -> CommandPrincipal {
    principal(PrincipalKind::Agent, id)
}

pub fn login(vault: &str, site: &str, password: &str) -> AddLogin {
    AddLogin {
        vault_id: vault.to_owned(),
        username: "alice@example.com".to_owned(),
        password: Plaintext::new(password.to_owned()),
        websites: vec![site.to_owned()],
        display_label: Some(format!("{site} login")),
        usage_hint: None,
    }
}

pub fn env(vault: &str, name: &str, value: &str) -> AddEnvironmentSecret {
    AddEnvironmentSecret {
        vault_id: vault.to_owned(),
        variable_name: name.to_owned(),
        value: Plaintext::new(value.to_owned()),
        label: Some(format!("{name} label")),
        usage_hint: None,
    }
}

pub fn contact(vault: &str) -> AddContact {
    AddContact {
        vault_id: vault.to_owned(),
        display_label: Some("Home".to_owned()),
        full_name: Some("Alice Example".to_owned()),
        email: Some("alice@example.com".to_owned()),
        phone: None,
        address: None,
        usage_hint: None,
    }
}

pub fn card(vault: &str) -> AddPaymentCard {
    AddPaymentCard {
        vault_id: vault.to_owned(),
        capture_handle: CaptureHandle::parse("capture-handle-1").unwrap(),
        nickname: Some("Work card".to_owned()),
        cardholder_name: Some("Alice Example".to_owned()),
        billing_address: None,
        usage_hint: None,
    }
}
