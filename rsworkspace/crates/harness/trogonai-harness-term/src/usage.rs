//! Cooperative host-authorized usage with retained, credential-free display state.

use futures_util::FutureExt;
use futures_util::future::LocalBoxFuture;
use trogonai_harness_host::{CancelToken, Clock};
use trogonai_harness_session::usage_menu::State;
use trogonai_harness_types::{MenuStep, UnixMillis};
use trogonai_harness_usage::cache::{Entry, Finished, Today};
use trogonai_harness_usage::dashboard::{Snapshot, Status};
use trogonai_harness_usage::fetch::{self, Failure, Origins, Reach};
use trogonai_harness_usage::host_authorized::Request;
use trogonai_harness_usage::policy::{self, FetchState, Plan, Trigger};
use trogonai_harness_usage::report::{Scope, parse_model_rows};
use trogonai_harness_usage::view::Views;

use crate::Runtime;

pub(crate) struct Usage {
    pub(crate) menu: State,
    entry: Entry,
    fetch: FetchState,
    status: Status,
    epoch: u64,
    pending: Option<LocalBoxFuture<'static, Result<Entry, Failure>>>,
}

impl Default for Usage {
    fn default() -> Self {
        Self {
            menu: State::default(),
            entry: Entry::default(),
            fetch: FetchState::default(),
            status: Status::Ready,
            epoch: 0,
            pending: None,
        }
    }
}

impl Usage {
    fn snapshot(&self, now: UnixMillis) -> Snapshot {
        Snapshot {
            views: Views::build(Some(&self.entry), now),
            status: self.status,
            label: "host-authorized AI Gateway".to_owned(),
            now,
            scope: Some(Scope::ApiKey),
            codex: None,
            grok: None,
            local_since: None,
            plan_limits: None,
            plan_failure: None,
        }
    }

    fn update(&mut self, now: UnixMillis) {
        self.menu
            .replace(self.snapshot(now), self.menu.generation.wrapping_add(1));
    }

    fn start(&mut self, now: UnixMillis, trigger: Trigger) {
        if !policy::due(trigger, self.menu.active, self.fetch, now) {
            return;
        }
        let plan = Plan::new(Scope::ApiKey, self.entry.finished_day(), now);
        self.start_with(now, load(plan, self.entry.clone(), now).boxed_local());
    }

    fn start_with(&mut self, now: UnixMillis, future: LocalBoxFuture<'static, Result<Entry, Failure>>) {
        self.epoch = self.epoch.wrapping_add(1);
        self.pending = Some(future);
        self.fetch.in_flight = true;
        self.fetch.last_start = Some(now);
        self.status = Status::Fetching;
        self.update(now);
    }

    fn finish(&mut self, result: Result<Entry, Failure>, now: UnixMillis) {
        self.fetch.in_flight = false;
        match result {
            Ok(entry) => {
                self.entry = entry;
                self.status = Status::Ready;
                self.fetch.failed_at = None;
            }
            Err(failure) => {
                self.status = Status::Failed(failure);
                self.fetch.failed_at = Some(now);
            }
        }
        self.update(now);
    }

    fn close(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.pending.take();
        self.fetch.in_flight = false;
        self.status = Status::Ready;
        self.menu.close();
    }
}

impl Runtime {
    fn usage_now(&self) -> UnixMillis {
        UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0))
    }

    pub(crate) fn open_host_usage(&self) {
        let now = self.usage_now();
        let mut usage = self.usage_menu.borrow_mut();
        let snapshot = usage.snapshot(now);
        usage.menu.open(snapshot, 0);
        usage.start(now, Trigger::Open);
        drop(usage);
        self.invalidate_usage();
    }

    pub(crate) fn close_host_usage(&self) {
        self.usage_menu.borrow_mut().close();
        self.invalidate_usage();
    }

    pub(crate) fn refresh_host_usage(&self) {
        self.usage_menu.borrow_mut().start(self.usage_now(), Trigger::Manual);
        self.invalidate_usage();
    }

    pub(crate) fn cycle_host_usage(&self, step: MenuStep) {
        let mut usage = self.usage_menu.borrow_mut();
        let period = match step {
            MenuStep::Next => usage.menu.period.next(),
            MenuStep::Previous => usage.menu.period.previous(),
        };
        usage.menu.set_period(period);
        drop(usage);
        self.invalidate_usage();
    }

    pub(crate) fn invalidate_usage(&self) {
        self.rendering
            .borrow_mut()
            .transcript
            .render_requests
            .request(trogonai_harness_render::render_request::Reason::Footer);
    }

    pub(crate) fn advance_host_usage(&self) {
        let now = self.usage_now();
        let (epoch, pending) = {
            let mut usage = self.usage_menu.borrow_mut();
            (usage.epoch, usage.pending.take())
        };
        if let Some(mut future) = pending {
            // Host calls may reenter presentation. Poll without a runtime state borrow.
            let ready = future.as_mut().now_or_never();
            let mut usage = self.usage_menu.borrow_mut();
            if !usage.menu.active || usage.epoch != epoch {
                return;
            }
            match ready {
                None => usage.pending = Some(future),
                Some(result) => {
                    usage.finish(result, now);
                    drop(usage);
                    self.invalidate_usage();
                }
            }
        } else if self.usage_menu.borrow().menu.active {
            self.usage_menu.borrow_mut().start(now, Trigger::Timer);
        }
    }
}

async fn load(plan: Plan, mut entry: Entry, now: UnixMillis) -> Result<Entry, Failure> {
    let transport = crate::WasiHttpTransport;
    let timer = crate::WasiTimer;
    let origins = Origins::production();
    let cancel = CancelToken::new();
    let read = async |range| {
        let request = Request::new(range).ok_or(Failure::BadResponse)?;
        let body = fetch::get_host_authorized(
            Reach {
                transport: &transport,
                timer: &timer,
                cancel: &cancel,
                origins: &origins,
            },
            request,
        )
        .await
        .map_err(|stop| match stop {
            fetch::Stop::Cancelled => Failure::Network,
            fetch::Stop::Failed(failure) => failure,
        })?;
        parse_model_rows(&body).map_err(|_| Failure::BadResponse)
    };
    entry.today = Some(Today {
        day: plan.day,
        at_ms: now,
        models: read(plan.today_range()).await?,
    });
    if plan.finished {
        let days_7 = read(plan.week_range()).await?;
        let month = match plan.month_range() {
            Some(range) => read(range).await?,
            None => Vec::new(),
        };
        entry.finished = Some(Finished {
            day: plan.day,
            at_ms: now,
            days_7,
            month,
        });
    }
    Ok(entry)
}

#[cfg(test)]
mod tests;
