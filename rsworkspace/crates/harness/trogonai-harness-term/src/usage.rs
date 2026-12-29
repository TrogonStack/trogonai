//! Cooperative host-authorized usage with retained, credential-free display state.

use async_trait::async_trait;
use futures_util::FutureExt;
use futures_util::future::LocalBoxFuture;
use trogonai_harness_host::{CancelToken, Clock, HttpError, HttpRequest, HttpResponse, HttpTransport, Timer};
use trogonai_harness_session::usage_menu::State;
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_types::{MenuStep, UnixMillis};
use trogonai_harness_usage::cache::{self, Entry, Finished, Today};
use trogonai_harness_usage::dashboard::{Snapshot, Status};
use trogonai_harness_usage::fetch::{self, Failure, Origins, Reach};
use trogonai_harness_usage::host_authorized::Request;
use trogonai_harness_usage::policy::{self, FetchState, Plan, Trigger};
use trogonai_harness_usage::report::{ModelRow, Scope, parse_model_rows};
use trogonai_harness_usage::view::Views;

use crate::Runtime;
use crate::constants::MAX_MODEL_NAME_BYTES;

pub(crate) struct Usage {
    pub(crate) menu: State,
    entry: Entry,
    fetch: FetchState,
    status: Status,
    last_failure: Option<Failure>,
    epoch: u64,
    cancel: Option<CancelToken>,
    pending: Option<LocalBoxFuture<'static, Result<Entry, Failure>>>,
}

impl Default for Usage {
    fn default() -> Self {
        Self {
            menu: State::default(),
            entry: Entry::default(),
            fetch: FetchState::default(),
            status: Status::Ready,
            last_failure: None,
            epoch: 0,
            cancel: None,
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

    fn start(&mut self, now: UnixMillis, trigger: Trigger) -> bool {
        if !policy::due(trigger, self.menu.active, self.fetch, now) {
            return false;
        }
        let plan = Plan::new(Scope::ApiKey, self.entry.finished_day(), now);
        let cancel = CancelToken::new();
        self.start_with_cancel(now, cancel.clone(), load(plan, now, cancel).boxed_local());
        true
    }

    fn start_with_cancel(
        &mut self,
        now: UnixMillis,
        cancel: CancelToken,
        future: LocalBoxFuture<'static, Result<Entry, Failure>>,
    ) {
        if let Some(previous) = self.cancel.replace(cancel) {
            previous.cancel();
        }
        self.epoch = self.epoch.wrapping_add(1);
        self.pending = Some(future);
        self.fetch.in_flight = true;
        self.fetch.last_start = Some(now);
        self.status = Status::Fetching;
        self.update(now);
    }

    fn finish(&mut self, result: Result<Entry, Failure>, now: UnixMillis) {
        self.fetch.in_flight = false;
        self.cancel = None;
        match result {
            Ok(mut fetched) => {
                sanitize_entry(&mut fetched);
                let merged = cache::merge(&self.entry, &fetched, now);
                if merged.valid() {
                    self.entry = merged;
                    self.last_failure = None;
                    self.status = Status::Ready;
                    self.fetch.failed_at = None;
                } else {
                    self.last_failure = Some(Failure::BadResponse);
                    self.status = Status::Failed(Failure::BadResponse);
                    self.fetch.failed_at = Some(now);
                }
            }
            Err(failure) => {
                self.last_failure = Some(failure);
                self.status = Status::Failed(failure);
                self.fetch.failed_at = Some(now);
            }
        }
        self.update(now);
    }

    fn close(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
        self.pending.take();
        self.fetch.in_flight = false;
        self.status = self.last_failure.map_or(Status::Ready, Status::Failed);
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
        let generation = usage.menu.generation.wrapping_add(1);
        usage.menu.open(snapshot, generation);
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
            let started = self.usage_menu.borrow_mut().start(now, Trigger::Timer);
            if started {
                self.invalidate_usage();
            }
        }
    }
}

struct HostAuthorizedTransport<T> {
    inner: T,
}

impl<T> HostAuthorizedTransport<T> {
    const fn new(inner: T) -> Self {
        Self { inner }
    }
}

fn is_host_denied(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("http-request-denied") || lower.contains("httprequestdenied")
}

#[async_trait]
impl<T: HttpTransport> HttpTransport for HostAuthorizedTransport<T> {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        match self.inner.send(request).await {
            Ok(response) => Ok(response),
            Err(HttpError::Transport { ref message, .. }) if is_host_denied(message) => Ok(HttpResponse {
                status: 403,
                headers: Default::default(),
                body: Box::pin(futures_util::stream::empty()),
            }),
            Err(error) => Err(error),
        }
    }
}

fn sanitize_rows(rows: &mut Vec<ModelRow>) {
    let mut folded: Vec<ModelRow> = Vec::with_capacity(rows.len());
    for mut row in rows.drain(..) {
        row.model = TerminalSafe::encode(row.model.as_bytes(), MAX_MODEL_NAME_BYTES).into_string();
        if let Some(existing) = folded.iter_mut().find(|entry| entry.model == row.model) {
            existing.totals.add(&row.totals);
        } else {
            folded.push(row);
        }
    }
    folded.sort_by(|left, right| {
        right
            .totals
            .total_cost
            .total_cmp(&left.totals.total_cost)
            .then_with(|| left.model.cmp(&right.model))
    });
    *rows = folded;
}

fn sanitize_entry(entry: &mut Entry) {
    if let Some(today) = &mut entry.today {
        sanitize_rows(&mut today.models);
    }
    if let Some(finished) = &mut entry.finished {
        sanitize_rows(&mut finished.days_7);
        sanitize_rows(&mut finished.month);
    }
}

async fn load(plan: Plan, now: UnixMillis, cancel: CancelToken) -> Result<Entry, Failure> {
    load_with(plan, now, &crate::WasiHttpTransport, &crate::WasiTimer, &cancel).await
}

async fn load_with(
    plan: Plan,
    now: UnixMillis,
    transport: &dyn HttpTransport,
    timer: &dyn Timer,
    cancel: &CancelToken,
) -> Result<Entry, Failure> {
    let transport = HostAuthorizedTransport::new(BorrowedTransport(transport));
    let origins = Origins::production();
    let read = async |range| {
        let request = Request::new(range).ok_or(Failure::BadResponse)?;
        let body = fetch::get_host_authorized(
            Reach {
                transport: &transport,
                timer,
                cancel,
                origins: &origins,
            },
            request,
        )
        .await
        .map_err(|stop| match stop {
            fetch::Stop::Cancelled => Failure::Network,
            fetch::Stop::Failed(failure) => failure,
        })?;
        let mut rows = parse_model_rows(&body).map_err(|_| Failure::BadResponse)?;
        sanitize_rows(&mut rows);
        Ok(rows)
    };
    let mut entry = Entry {
        today: Some(Today {
            day: plan.day,
            at_ms: now,
            models: read(plan.today_range()).await?,
        }),
        ..Entry::default()
    };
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

struct BorrowedTransport<'a>(&'a dyn HttpTransport);

#[async_trait]
impl HttpTransport for BorrowedTransport<'_> {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.0.send(request).await
    }
}

#[cfg(test)]
mod tests;
