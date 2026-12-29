//! Where owner queries read schedules from.

use std::{convert::Infallible, env::VarError};

use anyhow::{Context, Result, bail};
use async_nats::jetstream;
use sqlx::postgres::PgPoolOptions;
use tokio::time::sleep;
use trogon_scheduler::{PostgresSchedulesProjection, PostgresUrl, SchedulesProjector, query_host::ScheduleReadModel};
use trogon_std::env::ReadEnv;

use crate::constants::{
    ENV_POSTGRES_URL, ENV_READ_MODEL, POSTGRES_ACQUIRE_TIMEOUT, POSTGRES_CONNECTIONS, PROJECTOR_MAX_BACKOFF,
    PROJECTOR_MIN_BACKOFF,
};

#[cfg(test)]
mod tests;

#[derive(Debug)]
pub(super) enum Selection {
    NatsKv,
    Postgres(Box<PostgresUrl>),
}

impl Selection {
    /// Errors name the variables and never quote their values: the URL carries a password.
    pub(super) fn from_env(env: &impl ReadEnv) -> Result<Self> {
        match env.var(ENV_READ_MODEL).as_deref() {
            Ok("nats-kv") | Err(VarError::NotPresent) => Ok(Self::NatsKv),
            Ok("postgres") => {
                let url = match env.var(ENV_POSTGRES_URL) {
                    Ok(url) => url,
                    Err(VarError::NotPresent) => bail!("{ENV_READ_MODEL}=postgres requires {ENV_POSTGRES_URL}"),
                    Err(VarError::NotUnicode(_)) => bail!("{ENV_POSTGRES_URL} must be UTF-8"),
                };
                let url = PostgresUrl::parse(&url, env).with_context(|| format!("invalid {ENV_POSTGRES_URL}"))?;
                Ok(Self::Postgres(Box::new(url)))
            }
            _ => bail!("{ENV_READ_MODEL} must be nats-kv or postgres"),
        }
    }

    /// Returns a read model that holds every event recorded so far.
    pub(super) async fn open(
        self,
        js: &jetstream::Context,
        bucket: jetstream::kv::Store,
    ) -> Result<(ScheduleReadModel, Projection)> {
        let url = match self {
            Self::NatsKv => return Ok((bucket.into(), Projection(None))),
            Self::Postgres(url) => url,
        };
        let options = PgPoolOptions::new()
            .max_connections(POSTGRES_CONNECTIONS)
            .acquire_timeout(POSTGRES_ACQUIRE_TIMEOUT);
        let store = PostgresSchedulesProjection::connect(&url, options)
            .await
            .context("open the Postgres read model")?;
        let projector = SchedulesProjector::new(store.clone());
        projector.catch_up(js).await.context("fill the Postgres read model")?;
        Ok((store.into(), Projection(Some(projector))))
    }
}

/// The projector that keeps the selected read model current. The event store
/// itself maintains the KV one.
pub(super) struct Projection(Option<SchedulesProjector>);

impl Projection {
    /// Only the read model depends on Postgres, so its failures are retried here
    /// instead of stopping timers, deliveries and commands. Dropping the future
    /// stops the projector.
    pub(super) async fn run(self, js: &jetstream::Context) -> Infallible {
        match self.0 {
            Some(projector) => follow(projector, js).await,
            None => std::future::pending().await,
        }
    }
}

async fn follow(projector: SchedulesProjector, js: &jetstream::Context) -> Infallible {
    loop {
        let Err(error) = projector.run(js).await;
        let mut delay = PROJECTOR_MIN_BACKOFF;
        tracing::warn!(%error, retry_in = ?delay, "Postgres read model stopped following schedule events");
        loop {
            sleep(delay).await;
            delay = (delay * 2).min(PROJECTOR_MAX_BACKOFF);
            match projector.catch_up(js).await {
                Ok(()) => break,
                Err(error) => {
                    tracing::warn!(%error, retry_in = ?delay, "Postgres read model could not catch up");
                }
            }
        }
        tracing::info!("Postgres read model caught up");
    }
}
