use anyhow::anyhow;
use board_domain::gateway_ingress::ProviderLocation;

use super::constants::{EVENT_HEADER, UNKNOWN_DELIVERY};
use super::payload;
use super::types::GitHubCommand;
use crate::gateway_ingress::{GatewayDelivery, GatewayFailure, GatewayTranslator, TranslatedCommand};

#[derive(Clone, Copy, Debug, Default)]
pub struct GitHubTranslator;

impl GitHubTranslator {
    fn event_name<'a>(&self, delivery: &'a GatewayDelivery) -> Option<&'a str> {
        delivery
            .headers
            .get(EVENT_HEADER)
            .map(|value| value.as_str())
            .or_else(|| delivery.subject.rsplit('.').next())
    }

    fn is_handled_event(&self, event: &str) -> bool {
        matches!(
            event,
            "issues" | "pull_request" | "issue_comment" | "pull_request_review" | "pull_request_review_comment"
        )
    }
}

#[async_trait::async_trait]
impl GatewayTranslator for GitHubTranslator {
    type Command = GitHubCommand;

    async fn translate(
        &self,
        delivery: &GatewayDelivery,
    ) -> Result<Vec<TranslatedCommand<Self::Command>>, GatewayFailure> {
        if delivery.delivery_id.as_str() == UNKNOWN_DELIVERY {
            return Err(GatewayFailure::poison(anyhow!("GitHub delivery id is unknown")));
        }
        let Some(event) = self.event_name(delivery) else {
            return Err(GatewayFailure::poison(anyhow!("GitHub event name is missing")));
        };
        if !self.is_handled_event(event) {
            return Ok(Vec::new());
        }
        let action = payload::action(&delivery.payload).map_err(GatewayFailure::poison)?;
        match payload::translate(
            delivery.integration.integration_id(),
            event,
            &action,
            delivery.delivery_id.as_str(),
            &delivery.payload,
        ) {
            Ok(Some(parsed)) => {
                let location = ProviderLocation::github_repository(parsed.repository_id)
                    .map_err(|error| GatewayFailure::poison(anyhow!(error)))?;
                Ok(parsed
                    .commands
                    .into_iter()
                    .map(|command| TranslatedCommand::new(location.clone(), command))
                    .collect())
            }
            Ok(None) => Ok(Vec::new()),
            Err(error) => {
                let reason = error.to_string();
                let Some((repository_id, command)) =
                    payload::pending(event, delivery.delivery_id.as_str(), &delivery.payload, &reason)
                else {
                    return Err(GatewayFailure::poison(error));
                };
                let location = ProviderLocation::github_repository(repository_id)
                    .map_err(|error| GatewayFailure::poison(anyhow!(error)))?;
                Ok(vec![TranslatedCommand::new(location, command)])
            }
        }
    }
}
