use std::sync::Arc;

use anyhow::Result;
use board_runtime::gateway_ingress::{
    GatewayIngress, GatewayIngressConfig, GatewayIngressHandle,
    github::{GitHubCommandExecutor, GitHubTranslator},
};

use super::AuthorityGatewayIdentity;

pub(super) async fn start(gateway: Arc<crate::Gateway>, config: GatewayIngressConfig) -> Result<GatewayIngressHandle> {
    Box::pin(
        GatewayIngress::new(
            gateway.store.clone(),
            config,
            GitHubTranslator,
            GitHubCommandExecutor,
            AuthorityGatewayIdentity::new(gateway.as_ref().clone()),
        )
        .start(),
    )
    .await
}
