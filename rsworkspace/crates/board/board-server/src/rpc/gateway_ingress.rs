//! Operator surface for Board gateway ingress: binding provider locations to
//! Boards and managing the poison records of an integration.

use super::{Gateway, RpcResult, api, invalid, service_error};
use api::gateway_location::Location;
use board_domain::gateway_ingress::{GatewayBinding, GatewayIntegration, ProviderLocation};
use board_runtime::access::Caller;
use board_runtime::gateway_ingress::{GatewayPoisonReplayOutcome, GatewayReplayOperator};
use connectrpc::{ErrorCode, RequestContext, Response, ServiceRequest, ServiceResult};
use trogonai_board_coordination_proto::gateway_ingress::state_v1;

fn integration_in(source: String, integration_id: String) -> RpcResult<GatewayIntegration> {
    GatewayIntegration::new(source, integration_id).map_err(invalid)
}

fn integration_message_in(integration: Option<api::GatewayIntegration>) -> RpcResult<GatewayIntegration> {
    let integration = integration.ok_or_else(|| invalid("missing gateway integration"))?;
    integration_in(integration.source, integration.integration_id)
}

fn location_in(location: Option<api::GatewayLocation>) -> RpcResult<ProviderLocation> {
    match location
        .and_then(|location| location.location)
        .ok_or_else(|| invalid("missing gateway location"))?
    {
        Location::SlackChannel(channel) => ProviderLocation::slack_channel(channel.team_id, channel.channel_id),
        Location::GithubRepository(repository) => ProviderLocation::github_repository(repository.repository_id),
    }
    .map_err(invalid)
}

fn integration_out(integration: &GatewayIntegration) -> api::GatewayIntegration {
    api::GatewayIntegration {
        source: integration.source().to_owned(),
        integration_id: integration.integration_id().to_owned(),
        ..Default::default()
    }
}

fn location_out(location: &ProviderLocation) -> api::GatewayLocation {
    let location = match location {
        ProviderLocation::SlackChannel { team_id, channel_id } => {
            Location::SlackChannel(Box::new(api::GatewaySlackChannel {
                team_id: team_id.clone(),
                channel_id: channel_id.clone(),
                ..Default::default()
            }))
        }
        ProviderLocation::GitHubRepository { repository_id } => {
            Location::GithubRepository(Box::new(api::GatewayGitHubRepository {
                repository_id: *repository_id,
                ..Default::default()
            }))
        }
    };
    api::GatewayLocation {
        location: Some(location),
        ..Default::default()
    }
}

fn binding_out(binding: &GatewayBinding) -> api::GatewayLocationBinding {
    api::GatewayLocationBinding {
        integration: buffa::MessageField::some(integration_out(binding.integration())),
        location: buffa::MessageField::some(location_out(binding.location())),
        board_id: binding.board_id().to_owned(),
        ..Default::default()
    }
}

fn poison_record_out(record: state_v1::GatewayPoisonRecord) -> api::GatewayPoisonRecord {
    api::GatewayPoisonRecord {
        replayable: board_domain::gateway_ingress::poison_record_replayable(&record),
        delivery_id: record.delivery_id,
        subject: record.subject,
        reason: record.reason,
        payload_sha256: record.payload_sha256,
        recorded_at_ms: record.recorded_at_ms,
        expires_at_ms: record.expires_at_ms,
        replay_attempts: record.replay_attempts,
        ..Default::default()
    }
}

fn delivery_id_in(delivery_id: &str) -> RpcResult<&str> {
    if delivery_id.is_empty() {
        return Err(invalid("missing gateway delivery id"));
    }
    Ok(delivery_id)
}

/// The operator of one replay request. Board access can come from the Board
/// itself, such as a group grant, so the request's credential is resolved
/// again for every Board the replayed delivery writes to, the way a binding
/// change resolves it for its Board.
struct RequestOperator<'a> {
    gateway: &'a Gateway,
    ctx: &'a RequestContext,
    tenant: Caller,
}

#[async_trait::async_trait]
impl GatewayReplayOperator for RequestOperator<'_> {
    fn tenant_caller(&self) -> &Caller {
        &self.tenant
    }

    async fn board_caller(&self, board: &str) -> anyhow::Result<Option<Caller>> {
        match self.gateway.caller(self.ctx, board).await {
            Ok(caller) => Ok(Some(caller)),
            Err(error)
                if matches!(
                    error.code,
                    ErrorCode::PermissionDenied | ErrorCode::Unauthenticated | ErrorCode::NotFound
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(error.into()),
        }
    }
}

impl Gateway {
    pub(super) async fn handle_bind_gateway_location(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::BindGatewayLocationRequest>,
    ) -> ServiceResult<api::GatewayLocationBinding> {
        let p = input.to_owned_message();
        let integration = integration_message_in(p.integration.into_option())?;
        let location = location_in(p.location.into_option())?;
        let caller = self.caller(&ctx, &p.board_id).await?;
        let binding = self
            .store
            .bind_gateway_location(&caller, integration, location, &p.board_id)
            .await
            .map_err(service_error)?;
        Response::ok(binding_out(&binding))
    }

    pub(super) async fn handle_unbind_gateway_location(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::UnbindGatewayLocationRequest>,
    ) -> ServiceResult<api::UnboundGatewayLocation> {
        let p = input.to_owned_message();
        let integration = integration_message_in(p.integration.into_option())?;
        let location = location_in(p.location.into_option())?;
        let caller = self.caller(&ctx, &p.board_id).await?;
        let was_bound = self
            .store
            .unbind_gateway_location(&caller, &integration, &location, &p.board_id)
            .await
            .map_err(service_error)?;
        Response::ok(api::UnboundGatewayLocation {
            integration: buffa::MessageField::some(integration_out(&integration)),
            location: buffa::MessageField::some(location_out(&location)),
            was_bound,
            ..Default::default()
        })
    }

    pub(super) async fn handle_list_gateway_bindings(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListGatewayBindingsRequest>,
    ) -> ServiceResult<api::GatewayLocationBindings> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let bindings = self
            .store
            .list_gateway_bindings(&caller, &p.board_id)
            .await
            .map_err(service_error)?;
        Response::ok(api::GatewayLocationBindings {
            entries: bindings.iter().map(binding_out).collect(),
            ..Default::default()
        })
    }

    pub(super) async fn handle_list_gateway_poison_records(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListGatewayPoisonRecordsRequest>,
    ) -> ServiceResult<api::GatewayPoisonRecords> {
        let p = input.to_owned_message();
        let integration = integration_in(p.source, p.integration_id)?;
        let caller = self.caller(&ctx, "").await?;
        let records = self
            .store
            .list_gateway_poison(&caller, &integration)
            .await
            .map_err(service_error)?;
        Response::ok(api::GatewayPoisonRecords {
            entries: records.into_iter().map(poison_record_out).collect(),
            ..Default::default()
        })
    }

    pub(super) async fn handle_dismiss_gateway_poison_record(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::DismissGatewayPoisonRecordRequest>,
    ) -> ServiceResult<api::DismissedGatewayPoisonRecord> {
        let p = input.to_owned_message();
        let integration = integration_in(p.source, p.integration_id)?;
        let delivery_id = delivery_id_in(&p.delivery_id)?;
        let caller = self.caller(&ctx, "").await?;
        let recorded_at_ms = self
            .store
            .dismiss_gateway_poison(&caller, &integration, delivery_id, p.recorded_at_ms)
            .await
            .map_err(service_error)?;
        Response::ok(api::DismissedGatewayPoisonRecord {
            delivery_id: p.delivery_id,
            recorded_at_ms,
            ..Default::default()
        })
    }

    pub(super) async fn handle_replay_gateway_poison_record(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ReplayGatewayPoisonRecordRequest>,
    ) -> ServiceResult<api::ReplayedGatewayPoisonRecord> {
        let p = input.to_owned_message();
        let integration = integration_in(p.source, p.integration_id)?;
        let delivery_id = delivery_id_in(&p.delivery_id)?;
        let operator = RequestOperator {
            gateway: self,
            ctx: &ctx,
            tenant: self.caller(&ctx, "").await?,
        };
        let outcome = self
            .store
            .replay_gateway_poison(&operator, &integration, delivery_id, p.recorded_at_ms)
            .await
            .map_err(service_error)?;
        let (succeeded, reason) = match outcome {
            GatewayPoisonReplayOutcome::Succeeded => (true, String::new()),
            GatewayPoisonReplayOutcome::Failed { reason } => (false, reason),
        };
        Response::ok(api::ReplayedGatewayPoisonRecord {
            delivery_id: p.delivery_id,
            succeeded,
            reason,
            ..Default::default()
        })
    }
}
