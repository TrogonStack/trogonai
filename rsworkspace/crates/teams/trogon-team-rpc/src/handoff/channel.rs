mod commands;
mod request;

use async_nats::jetstream;
use std::num::NonZeroU32;
use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind};
use trogon_peer::TrustedPeerOwner;
use trogon_team::ChannelPrincipal;
use trogon_team_nats::{ChannelJetStreamStore, ChannelStoreConfig, ChannelVault};
use trogon_team_service::{TeamCaller, TeamOperation, TeamPolicy, TeamServiceError as Error};
use trogonai_proto::teams::TenantId;

use super::Host;
use crate::Membership;
use request::Request;

pub(super) struct Channels {
    store: ChannelJetStreamStore,
    vault: ChannelVault,
    // Keep the last membership check and the release of decrypted posts in
    // the same critical section as leave/rejoin on the single active host.
    gate: tokio::sync::Mutex<()>,
}

struct Actor {
    principal: CommandPrincipal,
    member: ChannelPrincipal,
}

impl Channels {
    pub(super) async fn open(
        js: jetstream::Context,
        tenant: &TenantId,
        capacity: NonZeroU32,
        key: [u8; 32],
    ) -> anyhow::Result<Self> {
        let config = ChannelStoreConfig::new(tenant.clone(), capacity)?;
        Ok(Self {
            store: ChannelJetStreamStore::open(js.clone(), &config).await?,
            vault: ChannelVault::open(js, &tenant.value, key, capacity).await?,
            gate: tokio::sync::Mutex::new(()),
        })
    }
}

impl Host {
    pub(crate) async fn person_channel(
        &self,
        service: &Membership,
        caller: &TeamCaller,
        method: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, Error> {
        let request = Request::decode(method, body, &self.tenant, &self.project)?;
        let team = service.get_team(caller, request.query()).await?.team;
        let scope = team.scope.as_option().ok_or(Error::InvalidHistory)?;
        let operation = if request.action.admin() {
            TeamOperation::ManageChannels
        } else {
            TeamOperation::ParticipateInChannels
        };
        let actor = Actor {
            principal: caller.principal().clone(),
            member: ChannelPrincipal::new(format!("person:{}", caller.principal().id().as_str()))
                .map_err(|_| Error::Denied)?,
        };
        let _guard = self.channels.gate.lock().await;
        self.administrators
            .authorize(caller.principal(), scope, operation)
            .await?;
        let reply = self.channels.execute(&actor, request.stream, request.action).await?;
        self.administrators
            .authorize(caller.principal(), scope, operation)
            .await?;
        Ok(reply)
    }

    pub(super) async fn agent_channel(
        &self,
        owner: &TrustedPeerOwner,
        method: &str,
        body: &[u8],
    ) -> Result<Vec<u8>, Error> {
        let request = Request::decode(method, body, &self.tenant, &self.project)?;
        if request.action.admin() {
            return Err(Error::Denied);
        }
        let _guard = self.channels.gate.lock().await;
        let binding = self.binding(owner).await?;
        if binding.team != request.stream.scope().team_id {
            return Err(Error::Denied);
        }
        let history = self
            .store
            .history(binding.identity.peer_id())
            .await
            .map_err(|_| Error::Unavailable)?;
        let facts = history.enrollment().ok_or(Error::Denied)?;
        if facts.identity() != &binding.identity || facts.collaboration() != &binding.collaboration {
            return Err(Error::Denied);
        }
        let actor = Actor {
            principal: CommandPrincipal::new(
                PrincipalKind::Agent,
                PrincipalId::new(&binding.agent).map_err(|_| Error::Denied)?,
            ),
            member: ChannelPrincipal::new(format!("agent:{}", binding.agent)).map_err(|_| Error::Denied)?,
        };
        let reply = self.channels.execute(&actor, request.stream, request.action).await?;
        if self.binding(owner).await? != binding {
            return Err(Error::Denied);
        }
        Ok(reply)
    }
}
