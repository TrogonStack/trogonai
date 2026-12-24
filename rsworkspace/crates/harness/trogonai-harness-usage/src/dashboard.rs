//! `/usage`'s front door: shows what is cached for the sign-in at once, and
//! fetches from the provider on a worker thread when the policy allows.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use futures_executor::block_on;
use trogonai_harness_host::{CancelToken, Clock, HttpTransport, PrivateStore, Timer};
use trogonai_harness_types::ProviderId;
use trogonai_harness_types::config::CredentialSource;
use trogonai_harness_types::time::UnixMillis;

use crate::cache::{self, Entry, Finished, Identity, Stamped, StoreError, Today, Waiting};
use crate::credential::{Credential, Unavailable};
use crate::day::UtcDay;
use crate::fetch::{self, Failure, Origins, Reach, Request, Service, Stop};
use crate::local::{self, Ledger, LedgerUnavailableError, LocalRecord, LocalSignIn};
use crate::opencode::PlanUsage;
use crate::policy::{self, DayRange, FetchState, Plan, Trigger};
use crate::report::{self, Budget, ModelRow, RequestPath, Scope};
use crate::view::{Period, View, Views};
use crate::{codex, grok, opencode};

/// What `/usage` reaches the outside world through.
#[derive(Clone)]
pub struct Host {
    /// The HTTP client.
    pub transport: Arc<dyn HttpTransport>,
    /// Wall time, which days and fetch stamps are read from.
    pub clock: Arc<dyn Clock>,
    /// What request timeouts and lock waits sleep on.
    pub timer: Arc<dyn Timer>,
    /// The home directory the cache lives under, or `None` when there is no
    /// usable one; fetches still show, kept in memory only.
    pub home: Option<PrivateStore>,
    /// Where the services are.
    pub origins: Origins,
    /// What the runtime recorded for a sign-in whose provider reports no usage, or
    /// `None` when such a sign-in has nothing to show.
    pub local: Option<Arc<dyn Ledger>>,
}

impl Host {
    fn now(&self) -> UnixMillis {
        UnixMillis::from_system_time(self.clock.now()).unwrap_or(UnixMillis::new(0))
    }
}

/// Where `/usage` stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// The numbers shown are the latest fetched.
    Ready,
    /// A fetch is running.
    Fetching,
    /// The last fetch failed; what was cached stays on screen.
    Failed(Failure),
    /// There is nothing to fetch with.
    Unavailable(Unavailable),
}

/// Everything `/usage` shows at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    /// A view per period.
    pub views: Views,
    /// Where the dashboard stands.
    pub status: Status,
    /// Who the numbers belong to.
    pub label: String,
    /// When the snapshot was taken.
    pub now: UnixMillis,
    /// Whose usage this is; `None` without a usable sign-in.
    pub scope: Option<Scope>,
    /// For [`Scope::Codex`]: the ChatGPT plan's limits, when fetched.
    pub codex: Option<Stamped<codex::Usage>>,
    /// For [`Scope::Grok`]: the Grok plan's allowance, when fetched.
    pub grok: Option<Stamped<grok::Usage>>,
    /// For [`Scope::Local`]: when the runtime's own record starts, when it holds
    /// anything.
    pub local_since: Option<UnixMillis>,
    /// For [`Scope::Local`] on a provider that reports plan limits: the
    /// limits, when fetched.
    pub plan_limits: Option<Stamped<Vec<codex::Limit>>>,
    /// Why the plan limits could not be read, when they could not. The
    /// runtime's own record still shows.
    pub plan_failure: Option<Failure>,
}

impl Snapshot {
    /// The view of `period`.
    #[must_use]
    pub const fn of(&self, period: Period) -> &View {
        self.views.of(period)
    }

    /// The member's budget, when AI Gateway reported one.
    #[must_use]
    pub fn budget(&self) -> Option<Budget> {
        self.of(Period::Today).budget
    }

    /// The UTC day the budget next resets, when known.
    #[must_use]
    pub fn budget_reset_day(&self) -> Option<UtcDay> {
        self.budget()?.period.reset_day(self.today())
    }

    /// Codex tokens for `period` from ChatGPT's daily activity, when known.
    #[must_use]
    pub fn codex_tokens(&self, period: Period) -> Option<u64> {
        let profile = self.codex.as_ref()?.value.profile.as_ref()?;
        let range = self.days(period);
        profile.tokens_between(range.first, range.last)
    }

    /// Each Codex model and speed's share of `period`, largest first.
    #[must_use]
    pub fn codex_model_shares(&self, period: Period) -> Vec<codex::Share> {
        let range = self.days(period);
        self.codex_breakdown()
            .map(|b| b.model_shares(range.first, range.last))
            .unwrap_or_default()
    }

    /// Each surface's share of `period`, largest first.
    #[must_use]
    pub fn codex_surface_shares(&self, period: Period) -> Vec<codex::Share> {
        let range = self.days(period);
        self.codex_breakdown()
            .map(|b| b.surface_shares(range.first, range.last))
            .unwrap_or_default()
    }

    /// Every Codex model and speed over all the breakdown's days: the names a
    /// model table makes room for in every period.
    #[must_use]
    pub fn codex_models_all(&self) -> Vec<codex::Share> {
        self.codex_breakdown()
            .map(|b| b.model_shares(UtcDay::new(i64::MIN), UtcDay::new(i64::MAX)))
            .unwrap_or_default()
    }

    /// Every surface over all the breakdown's days, largest first.
    #[must_use]
    pub fn codex_surfaces_all(&self) -> Vec<codex::Share> {
        self.codex_breakdown()
            .map(|b| b.surface_shares(UtcDay::new(i64::MIN), UtcDay::new(i64::MAX)))
            .unwrap_or_default()
    }

    /// The Codex usage breakdown, when fetched.
    #[must_use]
    pub fn codex_breakdown(&self) -> Option<&codex::Breakdown> {
        self.codex.as_ref()?.value.breakdown.as_ref()
    }

    /// The day the runtime's own record starts, when that is inside `period`: the
    /// period's numbers before it were never recorded.
    #[must_use]
    pub fn recorded_since(&self, period: Period) -> Option<UtcDay> {
        let since = UtcDay::of(self.local_since?);
        (since > self.days(period).first).then_some(since)
    }

    /// When the numbers on screen were fetched, if any are shown.
    #[must_use]
    pub fn fetched_at(&self) -> Option<UnixMillis> {
        match self.scope {
            Some(Scope::Codex) => self.codex.as_ref().map(|c| c.at_ms),
            Some(Scope::Grok) => self.grok.as_ref().map(|g| g.at_ms),
            _ => self.of(Period::Today).fetched_at,
        }
    }

    fn today(&self) -> UtcDay {
        UtcDay::of(self.now)
    }

    fn days(&self, period: Period) -> DayRange {
        let today = self.today();
        DayRange {
            first: period.first_day(today),
            last: today,
        }
    }
}

struct Session {
    identity: Identity,
    credential: Credential,
}

#[derive(Default)]
struct State {
    is_open: bool,
    fetch: FetchState,
    owed: bool,
    session: Option<Session>,
    local: Option<LocalSignIn>,
    local_since: Option<UnixMillis>,
    plan: Option<PlanUsage>,
    plan_limits: Option<Stamped<Vec<codex::Limit>>>,
    plan_failure: Option<Failure>,
    unavailable: Option<Unavailable>,
    entry: Option<Entry>,
    failure: Option<Failure>,
    cancel: CancelToken,
    worker: Option<JoinHandle<()>>,
}

struct Shared {
    host: Host,
    state: Mutex<State>,
    generation: AtomicU64,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn bump(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    fn read_cache(&self, identity: &Identity) -> Option<Entry> {
        let home = self.host.home.as_ref()?;
        block_on(cache::read(home, identity))
    }

    fn reload_entry(&self, state: &mut State) {
        let Some(session) = &state.session else {
            return;
        };
        let Some(fresh) = self.read_cache(&session.identity) else {
            return;
        };
        let merged = match &state.entry {
            None => fresh,
            Some(current) => {
                cache::own(&session.identity, &cache::merge(current, &fresh, self.host.now())).unwrap_or(fresh)
            }
        };
        state.entry = Some(merged);
    }

    fn entry_for(&self, identity: &Identity) -> Option<Entry> {
        let state = self.lock();
        let session = state.session.as_ref()?;
        if &session.identity != identity {
            return None;
        }
        cache::own(identity, state.entry.as_ref()?).ok()
    }

    fn install(&self, state: &mut State, credential: Option<&Credential>) {
        let Some(credential) = credential else {
            drop_session(state, Unavailable::NoGatewaySignIn);
            return;
        };
        let team = credential.team.as_deref().unwrap_or_default();
        if credential.scope == Scope::Member && team.is_empty() {
            drop_session(state, Unavailable::NoTeam);
            return;
        }
        let identity = Identity::of(credential.scope, &credential.subject, team);
        if let Some(session) = &mut state.session
            && session.identity == identity
        {
            session.credential.bearer = credential.bearer.clone();
            return;
        }
        state.session = Some(Session {
            identity: identity.clone(),
            credential: credential.clone(),
        });
        state.local = None;
        state.local_since = None;
        state.plan = None;
        state.plan_limits = None;
        state.plan_failure = None;
        state.unavailable = None;
        state.failure = None;
        state.fetch.last_start = None;
        state.fetch.failed_at = None;
        state.owed = true;
        state.entry = self.read_cache(&identity);
    }

    fn install_local(&self, state: &mut State, sign_in: &LocalSignIn, plan: Option<PlanUsage>) {
        if self.host.local.is_none() {
            drop_session(state, Unavailable::UnsupportedProvider);
            return;
        }
        if state.local.as_ref() != Some(sign_in) {
            state.entry = None;
            state.local_since = None;
            state.plan_limits = None;
            state.plan_failure = None;
        }
        state.plan = plan;
        state.session = None;
        state.local = Some(sign_in.clone());
        state.unavailable = None;
        state.failure = None;
        state.owed = true;
    }

    fn maybe_read_local(self: &Arc<Self>, state: &mut State, trigger: Trigger) -> bool {
        let (Some(ledger), Some(sign_in)) = (&self.host.local, &state.local) else {
            return false;
        };
        let now = self.host.now();
        if !policy::local_due(trigger, state.is_open, state.fetch, now) {
            return false;
        }
        let (ledger, sign_in, cancel) = (Arc::clone(ledger), sign_in.clone(), CancelToken::new());
        let plan = state.plan.clone();
        if let Some(previous) = state.worker.take() {
            let _ = previous.join();
        }
        state.cancel = cancel.clone();
        let shared = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("trogonai-usage-fetch".to_owned())
            .spawn(move || {
                let read = block_on(ledger.read(&sign_in, &cancel));
                let limits = plan.map(|plan| block_on(shared.fetch_plan_limits(&plan, &cancel)));
                shared.finish_local(&sign_in, read, limits, now);
            });
        let Ok(worker) = spawned else {
            return false;
        };
        state.worker = Some(worker);
        state.fetch.in_flight = true;
        state.fetch.last_start = Some(now);
        state.owed = false;
        true
    }

    /// Reads a plan's limits through the host's transport, within the usual
    /// timeout. A cancelled read answers `None`: nothing changes.
    async fn fetch_plan_limits(
        &self,
        plan: &PlanUsage,
        cancel: &CancelToken,
    ) -> Option<Result<Vec<codex::Limit>, Failure>> {
        let reach = fetch::Reach {
            transport: self.host.transport.as_ref(),
            timer: self.host.timer.as_ref(),
            cancel,
            origins: &self.host.origins,
        };
        match fetch::get_plan_usage(reach, plan).await {
            Ok(body) => Some(opencode::parse(&body).map_err(|_| Failure::BadResponse)),
            Err(Stop::Failed(failure)) => Some(Err(failure)),
            Err(Stop::Cancelled) => None,
        }
    }

    fn finish_local(
        &self,
        sign_in: &LocalSignIn,
        read: Result<LocalRecord, LedgerUnavailableError>,
        limits: Option<Option<Result<Vec<codex::Limit>, Failure>>>,
        started: UnixMillis,
    ) {
        let mut state = self.lock();
        state.fetch.in_flight = false;
        if state.local.as_ref() == Some(sign_in) {
            match read {
                Ok(record) => {
                    state.entry = Some(local::entry(&record.completions, self.host.now()));
                    state.local_since = record.since;
                    state.failure = None;
                }
                Err(_) => state.failure = Some(Failure::Ledger),
            }
            // A failed read keeps the limits last shown, as a failed report
            // keeps the numbers cached before it.
            match limits.flatten() {
                Some(Ok(value)) => {
                    state.plan_limits = Some(Stamped { at_ms: started, value });
                    state.plan_failure = None;
                }
                Some(Err(failure)) => state.plan_failure = Some(failure),
                None => {}
            }
        }
        drop(state);
        self.bump();
    }

    fn start(self: &Arc<Self>, state: &mut State, trigger: Trigger) -> bool {
        if state.local.is_some() {
            self.maybe_read_local(state, trigger)
        } else {
            self.maybe_start(state, trigger)
        }
    }

    fn maybe_start(self: &Arc<Self>, state: &mut State, trigger: Trigger) -> bool {
        let Some(session) = &state.session else {
            return false;
        };
        let now = self.host.now();
        if !policy::due(trigger, state.is_open, state.fetch, now) {
            return false;
        }
        let scope = session.credential.scope;
        self.reload_entry(state);
        let Some(session) = &state.session else {
            return false;
        };
        let finished_day = state.entry.as_ref().and_then(Entry::finished_day);
        let job = Job {
            identity: session.identity.clone(),
            credential: session.credential.clone(),
            plan: Plan::new(scope, finished_day, now),
            started: now,
            cancel: CancelToken::new(),
        };
        if let Some(previous) = state.worker.take() {
            let _ = previous.join();
        }
        state.cancel = job.cancel.clone();
        let shared = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("trogonai-usage-fetch".to_owned())
            .spawn(move || {
                let outcome = block_on(fetch_all(&shared, &job));
                shared.finish(&job, outcome);
            });
        let Ok(worker) = spawned else {
            return false;
        };
        state.worker = Some(worker);
        state.fetch.in_flight = true;
        state.fetch.last_start = Some(now);
        state.owed = false;
        true
    }

    fn finish(&self, job: &Job, outcome: Outcome) {
        let mut state = self.lock();
        state.fetch.in_flight = false;
        let current = state.session.as_ref().is_some_and(|s| s.identity == job.identity);
        match outcome {
            Outcome::Stored(entry) => {
                state.fetch.failed_at = None;
                if current {
                    state.owed = false;
                    state.failure = None;
                    state.entry = Some(*entry);
                }
            }
            Outcome::Failed(failure) => {
                if current {
                    state.owed = false;
                    state.fetch.failed_at = Some(self.host.now());
                    state.failure = Some(failure);
                }
            }
            Outcome::Cancelled => {}
        }
        drop(state);
        self.bump();
    }
}

fn drop_session(state: &mut State, reason: Unavailable) {
    state.session = None;
    state.local = None;
    state.local_since = None;
    state.plan = None;
    state.plan_limits = None;
    state.plan_failure = None;
    state.entry = None;
    state.unavailable = Some(reason);
}

/// `/usage`'s state for one process: the sign-in it reads with, what it has
/// cached, and the fetch it may be running.
pub struct Dashboard {
    shared: Arc<Shared>,
    watch: Mutex<PlanWatch>,
}

mod constants;
use constants::PLAN_WATCH_FLOOR_MS;

/// What a background plan read returned; `None` when it was cancelled.
type PlanRead = Option<Result<Vec<codex::Limit>, Failure>>;

/// The plan limits read after turns, to warn as a window fills up.
#[derive(Default)]
struct PlanWatch {
    /// Where the limits were last read; another place starts afresh.
    url: Option<String>,
    last_start: Option<UnixMillis>,
    worker: Option<JoinHandle<PlanRead>>,
    cancel: CancelToken,
    /// Limits a finished read returned that have not been warned about yet.
    finished: Option<Vec<codex::Limit>>,
    /// The limits the last successful read returned, for the status line.
    latest: Option<Vec<codex::Limit>>,
    warnings: opencode::PlanWarnings,
}

impl PlanWatch {
    /// Joins the read, keeping what it returned when it succeeded.
    fn collect(&mut self) {
        if let Some(worker) = self.worker.take()
            && let Ok(Some(Ok(limits))) = worker.join()
        {
            self.latest = Some(limits.clone());
            self.finished = Some(limits);
        }
    }

    fn stop(&mut self) {
        self.cancel.cancel();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Dashboard {
    /// A closed dashboard.
    #[must_use]
    pub fn new(host: Host) -> Self {
        Self {
            shared: Arc::new(Shared {
                host,
                state: Mutex::new(State::default()),
                generation: AtomicU64::new(0),
            }),
            watch: Mutex::new(PlanWatch::default()),
        }
    }

    /// Reads `plan`'s limits in the background after a turn finished, unless
    /// a read is running or one started within the last two minutes. `None`
    /// stops watching, as when the provider changes to one without a plan.
    ///
    /// Answers whether a read started. Never waits on the network.
    pub fn watch_plan_after_turn(&self, plan: Option<PlanUsage>) -> bool {
        let mut watch = self.lock_watch();
        let Some(plan) = plan else {
            watch.stop();
            *watch = PlanWatch::default();
            return false;
        };
        if watch.url.as_deref() != Some(plan.url()) {
            watch.stop();
            *watch = PlanWatch {
                url: Some(plan.url().to_owned()),
                ..PlanWatch::default()
            };
        }
        if watch.worker.is_some() {
            return false;
        }
        let now = self.shared.host.now();
        if watch
            .last_start
            .is_some_and(|last| now.as_millis().saturating_sub(last.as_millis()) < PLAN_WATCH_FLOOR_MS)
        {
            return false;
        }
        let cancel = CancelToken::new();
        let shared = Arc::clone(&self.shared);
        let worker_cancel = cancel.clone();
        let spawned = std::thread::Builder::new()
            .name("trogonai-plan-usage".to_owned())
            .spawn(move || block_on(shared.fetch_plan_limits(&plan, &worker_cancel)));
        let Ok(worker) = spawned else {
            return false;
        };
        watch.cancel = cancel;
        watch.worker = Some(worker);
        watch.last_start = Some(now);
        true
    }

    /// The warnings a finished background read calls for, each once per
    /// window period. Empty while a read runs, and after a failed one: `/usage`
    /// reports failures.
    pub fn take_plan_warnings(&self) -> Vec<opencode::PlanWarning> {
        let mut watch = self.lock_watch();
        if watch.worker.as_ref().is_some_and(JoinHandle::is_finished) {
            watch.collect();
        }
        match watch.finished.take() {
            Some(limits) => watch.warnings.new_warnings(&limits),
            None => Vec::new(),
        }
    }

    /// The limits the last successful background read returned, collecting a
    /// read that has finished since. `None` before the first one, or after the
    /// provider changed to one without a plan.
    pub fn latest_plan_limits(&self) -> Option<Vec<codex::Limit>> {
        let mut watch = self.lock_watch();
        if watch.worker.as_ref().is_some_and(JoinHandle::is_finished) {
            watch.collect();
        }
        watch.latest.clone()
    }

    /// Waits for the background plan read, if any, leaving its warnings to
    /// [`Dashboard::take_plan_warnings`].
    pub fn wait_for_plan_watch(&self) {
        self.lock_watch().collect();
    }

    fn lock_watch(&self) -> MutexGuard<'_, PlanWatch> {
        self.watch.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Opens on `credential`: shows what is cached for it at once, and fetches
    /// when the floor allows. Never waits on the network.
    pub fn open(&self, credential: Option<&Credential>) {
        let mut state = self.shared.lock();
        state.is_open = true;
        self.shared.install(&mut state, credential);
        self.shared.maybe_start(&mut state, Trigger::Open);
        drop(state);
        self.shared.bump();
    }

    /// Opens on what the runtime recorded for a sign-in whose provider reports no
    /// usage, read on the worker thread.
    pub fn open_local(&self, sign_in: &LocalSignIn) {
        self.open_local_with_plan(sign_in, None);
    }

    /// Opens the runtime's own record for `sign_in`, and, when `plan` names
    /// where its provider reports plan limits, reads those beside it.
    pub fn open_local_with_plan(&self, sign_in: &LocalSignIn, plan: Option<PlanUsage>) {
        let mut state = self.shared.lock();
        state.is_open = true;
        self.shared.install_local(&mut state, sign_in, plan);
        self.shared.maybe_read_local(&mut state, Trigger::Open);
        drop(state);
        self.shared.bump();
    }

    /// Opens on the runtime's own record when `source` on `provider` is a sign-in
    /// whose provider reports no usage, and on `reason` otherwise.
    pub fn open_unreported(
        &self,
        source: Option<CredentialSource>,
        provider: ProviderId,
        reason: Unavailable,
        plan: Option<PlanUsage>,
    ) {
        match source.and_then(|source| LocalSignIn::of(source, provider)) {
            Some(sign_in) => self.open_local_with_plan(&sign_in, plan),
            None => self.open_unavailable(reason),
        }
    }

    /// Opens with nothing to fetch with, showing why.
    pub fn open_unavailable(&self, reason: Unavailable) {
        let mut state = self.shared.lock();
        state.is_open = true;
        drop_session(&mut state, reason);
        drop(state);
        self.shared.bump();
    }

    /// Leaves the dashboard; a fetch in flight still finishes and is cached.
    pub fn close(&self) {
        self.shared.lock().is_open = false;
    }

    /// A refresh the person asked for. Returns whether a fetch started.
    pub fn refresh(&self) -> bool {
        let mut state = self.shared.lock();
        let started = self.shared.start(&mut state, Trigger::Manual);
        drop(state);
        if started {
            self.shared.bump();
        }
        started
    }

    /// Starts the periodic refresh when due, and a new sign-in's first fetch
    /// once the previous sign-in's has finished.
    pub fn tick(&self) {
        let mut state = self.shared.lock();
        let trigger = if state.owed { Trigger::Open } else { Trigger::Timer };
        let started = self.shared.start(&mut state, trigger);
        drop(state);
        if started {
            self.shared.bump();
        }
    }

    /// Changes whenever the snapshot may differ; redraw when it moves.
    #[must_use]
    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Acquire)
    }

    /// What `/usage` shows now, after reading what other runtime processes cached.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        let mut state = self.shared.lock();
        self.shared.reload_entry(&mut state);
        let now = self.shared.host.now();
        let entry = state.entry.as_ref();
        let status = if let Some(reason) = state.unavailable {
            Status::Unavailable(reason)
        } else if state.fetch.in_flight && (state.local.is_none() || entry.is_none()) {
            Status::Fetching
        } else if let Some(failure) = state.failure {
            Status::Failed(failure)
        } else {
            Status::Ready
        };
        let scope = match (&state.session, &state.local) {
            (Some(session), _) => Some(session.credential.scope),
            (None, Some(_)) => Some(Scope::Local),
            (None, None) => None,
        };
        let views = Views::build(entry, now);
        Snapshot {
            views: match scope {
                Some(Scope::Local) => views.by_tokens(),
                _ => views,
            },
            status,
            label: match (&state.session, &state.local) {
                (Some(session), _) => session.credential.label.clone(),
                (None, Some(sign_in)) => sign_in.label().to_owned(),
                (None, None) => String::new(),
            },
            now,
            scope,
            codex: entry.and_then(|e| e.codex.clone()),
            grok: entry.and_then(|e| e.grok.clone()),
            local_since: state.local.as_ref().and(state.local_since),
            plan_limits: state.local.as_ref().and(state.plan_limits.clone()),
            plan_failure: state.local.as_ref().and(state.plan_failure),
        }
    }

    /// Waits for the fetch in flight, if any.
    pub fn wait_for_fetch(&self) {
        let worker = self.shared.lock().worker.take();
        if let Some(worker) = worker {
            let _ = worker.join();
        }
    }
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        self.lock_watch().stop();
        self.shared.lock().cancel.cancel();
        self.wait_for_fetch();
    }
}

enum Outcome {
    Stored(Box<Entry>),
    Failed(Failure),
    Cancelled,
}

struct Job {
    identity: Identity,
    credential: Credential,
    plan: Plan,
    started: UnixMillis,
    cancel: CancelToken,
}

impl Job {
    fn request<'a>(&'a self, service: Service, path: &'a RequestPath) -> Request<'a> {
        let credential = &self.credential;
        Request {
            service,
            path,
            bearer: &credential.bearer,
            team: match (service, credential.scope) {
                (Service::Gateway, Scope::Member) => credential.team.as_deref(),
                _ => None,
            },
            account_id: match service {
                Service::Chatgpt | Service::Grok => credential.account_id.as_deref(),
                Service::Gateway | Service::VercelApi => None,
            },
        }
    }
}

async fn fetch_all(shared: &Shared, job: &Job) -> Outcome {
    let host = &shared.host;
    let reach = Reach {
        transport: host.transport.as_ref(),
        timer: host.timer.as_ref(),
        cancel: &job.cancel,
        origins: &host.origins,
    };
    let fetched = match collect(reach, job, host.now()).await {
        Ok(fetched) => fetched,
        Err(Stop::Cancelled) => return Outcome::Cancelled,
        Err(Stop::Failed(failure)) => return Outcome::Failed(failure),
    };
    let now = host.now();
    let held = shared.entry_for(&job.identity);
    let Some(home) = &host.home else {
        return unsaved(None, job, &fetched, now, held.as_ref());
    };
    let waiting = Waiting {
        clock: host.clock.as_ref(),
        timer: host.timer.as_ref(),
        cancel: &job.cancel,
    };
    match cache::store(home, &job.identity, &fetched, now, held.as_ref(), waiting).await {
        Ok(stored) => Outcome::Stored(Box::new(stored)),
        Err(StoreError::Invalid) => Outcome::Failed(Failure::Cache),
        Err(StoreError::Unavailable) => {
            let on_disk = cache::read(home, &job.identity).await;
            unsaved(on_disk, job, &fetched, now, held.as_ref())
        }
    }
}

fn unsaved(on_disk: Option<Entry>, job: &Job, fetched: &Entry, now: UnixMillis, held: Option<&Entry>) -> Outcome {
    let base = match (on_disk, held) {
        (Some(disk), Some(held)) => cache::merge(held, &disk, now),
        (Some(disk), None) => disk,
        (None, held) => held.cloned().unwrap_or_default(),
    };
    match cache::own(&job.identity, &cache::merge(&base, fetched, now)) {
        Ok(entry) => Outcome::Stored(Box::new(entry)),
        Err(_) => Outcome::Failed(Failure::Cache),
    }
}

async fn collect(reach: Reach<'_>, job: &Job, now: UnixMillis) -> Result<Entry, Stop> {
    match job.credential.scope {
        Scope::Codex => {
            return Ok(Entry {
                codex: Some(Stamped {
                    at_ms: job.started,
                    value: fetch_codex(reach, job, now).await?,
                }),
                ..Entry::default()
            });
        }
        Scope::Grok => {
            return Ok(Entry {
                grok: Some(Stamped {
                    at_ms: job.started,
                    value: fetch_grok(reach, job).await?,
                }),
                ..Entry::default()
            });
        }
        Scope::Local => return Ok(Entry::default()),
        Scope::Member | Scope::ApiKey => {}
    }
    let plan = job.plan;
    let mut fetched = Entry {
        today: Some(Today {
            day: plan.day,
            at_ms: job.started,
            models: fetch_rows(reach, job, plan.today_range()).await?,
        }),
        ..Entry::default()
    };
    if plan.finished {
        let days_7 = fetch_rows(reach, job, plan.week_range()).await?;
        let month = match plan.month_range() {
            Some(range) => fetch_rows(reach, job, range).await?,
            None => Vec::new(),
        };
        fetched.finished = Some(Finished {
            day: plan.day,
            at_ms: job.started,
            days_7,
            month,
        });
    }
    if plan.budget
        && let Some(budget) = optional(fetch_budget(reach, job).await)?.flatten()
    {
        fetched.budget = Some(Stamped {
            at_ms: job.started,
            value: budget,
        });
    }
    Ok(fetched)
}

/// A part that is extra: its failure keeps the rest, and the cache keeps
/// what it already has. Only a cancellation stops the fetch.
fn optional<T>(part: Result<T, Stop>) -> Result<Option<T>, Stop> {
    match part {
        Ok(value) => Ok(Some(value)),
        Err(Stop::Cancelled) => Err(Stop::Cancelled),
        Err(Stop::Failed(_)) => Ok(None),
    }
}

fn bad_response<T>(parsed: Result<T, crate::ParseError>) -> Result<T, Stop> {
    parsed.map_err(|_| Stop::Failed(Failure::BadResponse))
}

async fn fetch_rows(reach: Reach<'_>, job: &Job, range: DayRange) -> Result<Vec<ModelRow>, Stop> {
    let path =
        report::report_path(job.credential.scope, range.first, range.last).ok_or(Stop::Failed(Failure::BadResponse))?;
    let body = fetch::get(reach, job.request(Service::Gateway, &path)).await?;
    bad_response(report::parse_model_rows(&body))
}

async fn fetch_budget(reach: Reach<'_>, job: &Job) -> Result<Option<Budget>, Stop> {
    let Some(team) = job.credential.team.as_deref() else {
        return Ok(None);
    };
    let path = report::budget_path(team, job.plan.day);
    let body = fetch::get(reach, job.request(Service::VercelApi, &path)).await?;
    bad_response(report::parse_budget(&body))
}

async fn fetch_codex(reach: Reach<'_>, job: &Job, now: UnixMillis) -> Result<codex::Usage, Stop> {
    let path = RequestPath::new(codex::USAGE_PATH.to_owned());
    let body = fetch::get(reach, job.request(Service::Chatgpt, &path)).await?;
    let mut usage = bad_response(codex::parse(&body, now))?;
    let profile_path = RequestPath::new(codex::PROFILE_PATH.to_owned());
    usage.profile = optional(
        async {
            let body = fetch::get(reach, job.request(Service::Chatgpt, &profile_path)).await?;
            bad_response(codex::parse_profile(&body))
        }
        .await,
    )?;
    let today = job.plan.day;
    let breakdown_path = codex::breakdown_path(today.month_start().min(today.plus(-6)));
    usage.breakdown = optional(
        async {
            let body = fetch::get(reach, job.request(Service::Chatgpt, &breakdown_path)).await?;
            bad_response(codex::parse_breakdown(&body))
        }
        .await,
    )?;
    Ok(usage)
}

async fn fetch_grok(reach: Reach<'_>, job: &Job) -> Result<grok::Usage, Stop> {
    let path = RequestPath::new(grok::BILLING_PATH.to_owned());
    let body = fetch::get(reach, job.request(Service::Grok, &path)).await?;
    let mut usage = bad_response(grok::parse_billing(&body))?;
    let settings_path = RequestPath::new(grok::SETTINGS_PATH.to_owned());
    usage.settings = optional(
        async {
            let body = fetch::get(reach, job.request(Service::Grok, &settings_path)).await?;
            bad_response(grok::parse_settings(&body))
        }
        .await,
    )?;
    Ok(usage)
}

#[cfg(test)]
mod tests;
