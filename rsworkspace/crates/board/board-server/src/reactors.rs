use crate::Gateway;
use anyhow::{Context, Result};
use board_runtime::{Store, attachment_imports::AttachmentImports, schedules::Schedules, watchers::Watchers};
use std::time::Duration;
use trogon_std::env::{ReadEnv, SystemEnv};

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

    pub async fn reconcile(&self, gateway: &Gateway) -> Result<()> {
        let (scheduled, watched, attachments) =
            tokio::join!(self.scheduled(gateway), self.watched(gateway), self.attachments());
        scheduled.and(watched).and(attachments)
    }

    async fn attachments(&self) -> Result<()> {
        if let Some(imports) = &self.attachment_imports {
            imports.wake().await?;
            imports.reconcile().await?;
        }
        Ok(())
    }

    async fn scheduled(&self, gateway: &Gateway) -> Result<()> {
        let mut error = None;
        for (board, id) in self.schedules.due().await? {
            let result = Box::pin(self.schedules.step(&board, &id, async |owner| {
                gateway.auth.recall(&gateway.store, &board, owner).await
            }))
            .await;
            if let Err(err) = result {
                error = Some(err);
            }
        }
        error.map_or(Ok(()), Err)
    }

    async fn watched(&self, gateway: &Gateway) -> Result<()> {
        self.watchers.drain_audit().await;
        let mut error = None;
        for (board, id) in self.watchers.active().await? {
            let result = Box::pin(self.watchers.step(
                &board,
                &id,
                async |owner| {
                    Ok(gateway
                        .auth
                        .recall(&gateway.store, &board, owner)
                        .await?
                        .map(|caller| caller.access))
                },
                3,
                Duration::from_secs(1),
            ))
            .await;
            if let Err(err) = result {
                error = Some(err);
            }
        }
        if let Some(err) = error {
            return Err(err);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
