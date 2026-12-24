use crate::Gateway;
use anyhow::{Context, Result};
use board_domain::watcher::Owner;
use board_runtime::{
    Store,
    attachment_imports::AttachmentImports,
    schedules::Schedules,
    watchers::{RetryPolicy, Watchers},
};
use std::time::Duration;
use trogon_std::env::{ReadEnv, SystemEnv};

const WATCHER_RETRY: RetryPolicy = RetryPolicy {
    limit: 3,
    initial_backoff: Duration::from_secs(1),
};

pub struct Reactors {
    schedules: Schedules,
    watchers: Watchers,
    attachment_imports: Option<AttachmentImports>,
}
impl Reactors {
    pub async fn open(store: &Store) -> Result<Self> {
        Box::pin(Self::open_with_env(store, &SystemEnv)).await
    }

    pub async fn open_with_env(store: &Store, env: &impl ReadEnv) -> Result<Self> {
        let mut watchers = Watchers::open(store).await?;
        if let Some(project) = env.var_os("BOARD_AUDIT_PROJECT") {
            let tenant = env.var("BOARD_TENANT").context("missing audit tenant")?;
            watchers = watchers.with_platform_audit(&tenant, project.to_str().context("invalid audit project")?)?;
        }
        Ok(Self {
            schedules: Box::pin(Schedules::open(store)).await?,
            watchers,
            attachment_imports: Box::pin(AttachmentImports::open(store, env)).await?,
        })
    }

    /// Runs every reactor. Never returns.
    pub async fn run(&self, gateway: &Gateway) {
        let schedules = self
            .schedules
            .run(async |board: &str, owner: &Owner| gateway.auth.recall(&gateway.store, board, owner).await);
        let watchers = self.watchers.run(
            async |board: &str, owner: &Owner| {
                Ok(gateway
                    .auth
                    .recall(&gateway.store, board, owner)
                    .await?
                    .map(|caller| caller.access))
            },
            WATCHER_RETRY,
        );
        let attachments = async {
            match &self.attachment_imports {
                Some(imports) => Box::pin(imports.run()).await,
                None => std::future::pending().await,
            }
        };
        tokio::join!(Box::pin(schedules), Box::pin(watchers), Box::pin(attachments));
    }
}

#[cfg(test)]
mod tests;
