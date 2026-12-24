//! Connects Board schedules to the scheduler: it arms an alarm for each pending occurrence, runs
//! the scheduler that rings them, and works on every occurrence that rang.

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{Message, consumer::DeliverPolicy, stream};
use board_domain::{
    schedule::{ScheduleError, ScheduleStatus, ScheduleView},
    watcher::Owner,
};
use tokio_util::sync::CancellationToken;
use trogon_decider_nats::ensure_stream;
use trogon_nats::{LeaseRenewInterval, LeaseTtl, NatsKvLeaseConfig};
use trogon_scheduler::{
    leadership::run_as_leader,
    processor::execution::{ExecutionRuntime, worker::verify_message_scheduling_support},
};

use super::{
    Schedules, clock_ms,
    constants::{
        DUE_STREAM, DUE_SUBJECT, LEASE_BUCKET, LEASE_IO_TIMEOUT, LEASE_KEY, LEASE_RENEW_SECONDS, LEASE_TTL_SECONDS,
        RECHECK_DELAY, SCHEDULE_EVENTS, STANDBY_DELAY,
    },
};
use crate::{
    Store,
    access::Caller,
    durable::{Durable, Next},
    valid_schedule_id,
};

const ARM: Durable = Durable {
    name: "board_schedule_arm",
    filter: SCHEDULE_EVENTS,
    deliver: DeliverPolicy::All,
};
const DUE: Durable = Durable {
    name: "board_schedule_due",
    filter: DUE_SUBJECT,
    deliver: DeliverPolicy::All,
};

/// The occurrence an alarm rings for, as the alarm's message body.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub struct DueOccurrence {
    pub board: String,
    pub schedule: String,
    pub due_at_ms: u64,
}

impl DueOccurrence {
    fn awaited_by(&self, view: &ScheduleView) -> bool {
        matches!(
            view.status,
            ScheduleStatus::Pending { due_at_ms } | ScheduleStatus::Delivering { due_at_ms }
                if due_at_ms == self.due_at_ms
        )
    }
}

/// Opens the stream alarms ring on. The scheduler needs its publish acknowledged, and a rung alarm
/// has to outlive a Board that is down. Fails on a server that cannot ring alarms.
pub(super) async fn open_due_stream(store: &Store) -> Result<stream::Stream> {
    verify_message_scheduling_support(
        &store.js.client().server_info().version,
        &stream::Config {
            allow_message_schedules: true,
            ..Default::default()
        },
    )
    .context("Board schedules need a NATS server that supports message scheduling")?;
    Ok(ensure_stream(
        &store.js,
        stream::Config {
            name: DUE_STREAM.into(),
            subjects: vec![DUE_SUBJECT.into()],
            retention: stream::RetentionPolicy::WorkQueue,
            ..Default::default()
        },
    )
    .await?)
}

impl Schedules {
    /// Arms changed schedules and delivers the occurrences whose alarm rang. Alarms only ring while
    /// some process of the tenant is in [`run_scheduler`](Self::run_scheduler). `authenticate`
    /// returns the current caller of a schedule's owner on a board, or `None` when the owner lost
    /// access. Never returns.
    pub async fn run<A>(&self, authenticate: A)
    where
        A: AsyncFn(&str, &Owner) -> Result<Option<Caller>>,
    {
        let arm = ARM.drive(self.store.stream(), async |message: &Message| {
            self.arm_changed(message.subject.as_str()).await
        });
        let due = DUE.drive(&self.due, async |message: &Message| {
            let Ok(occurrence) = serde_json::from_slice::<DueOccurrence>(&message.payload) else {
                tracing::warn!(subject = %message.subject, "ignoring an alarm without an occurrence");
                return Ok(Next::Done);
            };
            self.occurrence_due(&occurrence, async |owner: &Owner| {
                authenticate(&occurrence.board, owner).await
            })
            .await
        });
        tokio::join!(arm, due);
    }

    /// Rings the tenant's alarms until `stop`, then hands the scheduler over. Stands by while
    /// another process rings them.
    pub async fn run_scheduler(&self, stop: CancellationToken) -> Result<()> {
        let lease = NatsKvLeaseConfig::new(
            LEASE_BUCKET,
            LEASE_KEY,
            LeaseTtl::from_secs(LEASE_TTL_SECONDS)?,
            LeaseRenewInterval::from_secs(LEASE_RENEW_SECONDS)?,
        )?;
        while !stop.is_cancelled() {
            let ring = async {
                let runtime = ExecutionRuntime::provision(self.store.js.client(), &self.timers);
                Box::pin(Box::pin(runtime).await?.run()).await
            };
            let ring = Box::pin(async {
                tokio::select! {
                    biased;
                    () = stop.cancelled() => Ok(()),
                    result = Box::pin(ring) => result,
                }
            });
            match Box::pin(run_as_leader(&self.store.js, &lease, LEASE_IO_TIMEOUT, ring)).await {
                Ok(None) => tracing::debug!("another Board process runs the scheduler"),
                Ok(Some(())) => {}
                Err(error) => tracing::warn!(%error, "Board scheduler failed and will restart"),
            }
            tokio::select! {
                () = stop.cancelled() => {}
                () = tokio::time::sleep(STANDBY_DELAY) => {}
            }
        }
        Ok(())
    }

    /// Arms the occurrence a changed schedule waits for. Whoever changes a schedule arms it too;
    /// this covers one that stopped between recording the change and arming the alarm.
    async fn arm_changed(&self, subject: &str) -> Result<Next> {
        let mut tokens = subject.split('.').skip(4);
        let board = tokens.next().context("missing board id")?;
        let id = tokens.nth(1).context("missing schedule id")?;
        let view = Self::load(&self.store, board, id).await?;
        self.arm(board, &view).await?;
        Ok(Next::Done)
    }

    /// Works on an occurrence whose alarm rang.
    ///
    /// The alarm stays with this reactor until the occurrence is settled, so a step that crashed
    /// or that another step holds is looked at again. Only then is the alarm's timer removed.
    pub async fn occurrence_due<A>(&self, due: &DueOccurrence, authenticate: A) -> Result<Next>
    where
        A: AsyncFn(&Owner) -> Result<Option<Caller>>,
    {
        let DueOccurrence {
            board,
            schedule,
            due_at_ms,
        } = due;
        ensure!(
            crate::valid_board_id(board) && valid_schedule_id(schedule),
            "alarm names an invalid schedule"
        );
        let view = match Self::load(&self.store, board, schedule).await {
            Ok(view) => view,
            Err(error) if error.downcast_ref::<ScheduleError>() == Some(&ScheduleError::Missing) => {
                return Ok(Next::Done);
            }
            Err(error) => return Err(error),
        };
        if due.awaited_by(&view) {
            // The server that rang the alarm can run ahead of this clock.
            let early = due_at_ms.saturating_sub(clock_ms()?);
            if early > 0 {
                return Ok(Next::Again(Duration::from_millis(early)));
            }
            let view = Box::pin(self.step(board, schedule, &authenticate)).await?;
            if due.awaited_by(&view) {
                return Ok(Next::Again(RECHECK_DELAY));
            }
        }
        if !self.release(board, schedule, *due_at_ms).await? {
            Box::pin(self.step(board, schedule, &authenticate)).await?;
            if !self.release(board, schedule, *due_at_ms).await? {
                return Ok(Next::Again(self.held_for(board, schedule).await?));
            }
        }
        self.retire(board, schedule, *due_at_ms).await?;
        Ok(Next::Done)
    }

    /// How long another step may still be running the command the schedule's lane holds.
    async fn held_for(&self, board: &str, id: &str) -> Result<Duration> {
        let now = clock_ms()?;
        Ok(self
            .reactor
            .lane(board, id)
            .await?
            .pending
            .map_or(RECHECK_DELAY, |pending| {
                Duration::from_millis(pending.lease_until_ms.saturating_sub(now)).max(RECHECK_DELAY)
            }))
    }
}
