//! The MCP runtime a session opened, and what can be read while a call holds
//! it.
//!
//! The two cells never overlap. `facts` is borrowed only inside synchronous
//! code and never across an await, so its `RefCell` cannot panic here.
//!
//! # No seam handed to a forward may call back into [`SessionMcp::lock`]
//!
//! This is a rule, not an observation. A forward that reached a second forward
//! inside its own future would wait on a lock it already holds, and with one
//! thread that wait never ends. Callback witnesses read synchronous facts and
//! the registry leased by the guarded call, without acquiring the session lock
//! again. Any new connection seam must preserve that ordering.

use std::cell::{Ref, RefCell};
use std::num::NonZeroU64;
use std::ops::{Deref, DerefMut};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures_util::lock::{Mutex, MutexGuard};

use trogonai_harness_mcp::elicitation::Capabilities;
use trogonai_harness_mcp::server_runtime::catalog::DiscoveryState;
use trogonai_harness_mcp::server_runtime::catalog_refresh::WatchedServer;
use trogonai_harness_mcp::server_runtime::catalog_snapshot::CatalogSnapshot;
use trogonai_harness_mcp::server_runtime::runtime::McpRuntime;
use trogonai_harness_mcp::tool_subscription::{ReaderFinish, ReaderStatus, SubscriptionState};

/// The ACP reader is the dispatch loop itself, which is still running while
/// any handler is: no subscription reader has finished.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ConnectionOpen;

impl ReaderStatus for ConnectionOpen {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
    }
}

/// The one [`ConnectionOpen`], borrowable for `'static`.
///
/// A [`SubscriptionState`] borrows the reader it was opened against, so a
/// subscription a session keeps between calls can only exist if that reader
/// outlives the session. This is that reader.
pub static CONNECTION_OPEN: ConnectionOpen = ConnectionOpen;

/// The runtime a session opened, and the subscriptions opened over its
/// connections.
#[derive(Debug)]
pub struct LiveMcp {
    /// The servers this session opened.
    pub runtime: McpRuntime,
    /// One slot per `runtime.servers`, aligned by index.
    pub subscriptions: Vec<Option<SubscriptionState<'static>>>,
}

impl LiveMcp {
    /// A runtime with the subscriptions its discovery pass opened.
    #[must_use]
    pub const fn new(runtime: McpRuntime, subscriptions: Vec<Option<SubscriptionState<'static>>>) -> Self {
        Self { runtime, subscriptions }
    }

    /// A runtime nothing is watching.
    #[must_use]
    pub const fn unwatched(runtime: McpRuntime) -> Self {
        Self::new(runtime, Vec::new())
    }
}

/// Where a runtime stood, in the four scalars a call is carried out against.
///
/// A call reads these once and then works on the servers, so they are taken
/// together rather than one field at a time: every one of them decides
/// something about the call before the first round trip, and a call that read
/// half of them from one moment and half from another would be authorized
/// against a runtime that never existed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct RuntimeMoment {
    /// Which runtime an authority is stamped against.
    pub generation: u64,
    /// Whether a discovery pass was still building the catalogs.
    pub discovering: bool,
    /// What every legacy connection was opened with.
    pub elicitation: Capabilities,
    /// Which round of legacy URL consent was current, or zero for none.
    pub legacy_url_generation: u64,
}

impl RuntimeMoment {
    fn of(runtime: &McpRuntime) -> Self {
        Self {
            generation: runtime.generation().get(),
            discovering: runtime.discovery == DiscoveryState::Loading,
            elicitation: runtime.elicitation(),
            legacy_url_generation: runtime.legacy_url_generation().map_or(0, NonZeroU64::get),
        }
    }
}

/// What can be read without waiting on a call in flight.
///
/// Everything here is a copy taken while the runtime was in hand.
#[derive(Clone, Debug, Default)]
pub struct McpFacts {
    /// Where the runtime stood.
    pub at: RuntimeMoment,
    /// The runtime's own retirement flag, so shutdown can raise it without
    /// waiting for the call that holds the runtime.
    pub retiring: Option<Arc<AtomicBool>>,
    /// The catalogs, as the two non-I/O readers walk them.
    pub catalog: Option<CatalogSnapshot>,
}

impl McpFacts {
    fn of(live: &LiveMcp) -> Self {
        Self {
            at: RuntimeMoment::of(&live.runtime),
            retiring: Some(live.runtime.retiring()),
            catalog: Some(CatalogSnapshot::of(&live.runtime)),
        }
    }
}

/// A session's MCP: the runtime behind a lock, and the facts beside it.
#[derive(Clone)]
pub struct SessionMcp {
    live: Rc<Mutex<Option<LiveMcp>>>,
    facts: Rc<RefCell<McpFacts>>,
}

impl SessionMcp {
    /// A session that has opened no runtime.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            live: Rc::new(Mutex::new(None)),
            facts: Rc::new(RefCell::new(McpFacts::default())),
        }
    }

    /// Whether two handles are handles on the same session's MCP.
    #[must_use]
    pub fn is_same(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.live, &other.live) && Rc::ptr_eq(&self.facts, &other.facts)
    }

    /// Reads the facts for a moment, without waiting on anything.
    ///
    /// # Panics
    ///
    /// Panics when the facts are being rebuilt, which happens only inside
    /// [`McpGuard`]'s drop and nothing can be reading them then.
    #[must_use]
    pub fn facts(&self) -> Ref<'_, McpFacts> {
        self.facts.borrow()
    }

    /// Whether this session has a runtime at all, answered without waiting on
    /// the call that may be holding it.
    #[must_use]
    pub fn is_live(&self) -> bool {
        self.facts.borrow().catalog.is_some()
    }

    /// Tells whatever is in flight that the runtime is going away.
    ///
    /// That ordering is the whole reason `retiring` is cached.
    pub fn signal_retiring(&self) {
        if let Some(flag) = self.facts.borrow().retiring.as_ref() {
            flag.store(true, Ordering::Release);
        }
    }

    /// Takes the runtime for the length of one call.
    pub async fn lock(&self) -> McpGuard<'_> {
        McpGuard {
            live: self.live.lock().await,
            facts: &self.facts,
        }
    }

    /// Puts a runtime in, and hands back whatever was there.
    ///
    /// The previous runtime is the caller's to retire; nothing is retired
    /// here, because retiring wants a `Waiters` and a `Tracer` this type has
    /// no business holding.
    pub async fn install(&self, live: Option<LiveMcp>) -> Option<LiveMcp> {
        let mut guard = self.live.lock().await;
        let previous = std::mem::replace(&mut *guard, live);
        *self.facts.borrow_mut() = guard.as_ref().map_or_else(McpFacts::default, McpFacts::of);
        previous
    }
}

impl std::fmt::Debug for SessionMcp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionMcp")
            .field("live", &self.is_live())
            .finish_non_exhaustive()
    }
}

/// The runtime, held for one call.
///
/// Dropping it rebuilds the facts from whatever it still holds, so the next
/// synchronous reader sees the catalogs as the call left them.
pub struct McpGuard<'session> {
    live: MutexGuard<'session, Option<LiveMcp>>,
    facts: &'session RefCell<McpFacts>,
}

impl McpGuard<'_> {
    /// The runtime, when the session has one.
    pub fn live(&mut self) -> Option<&mut LiveMcp> {
        self.live.as_mut()
    }

    /// The servers paired with their subscriptions, for the length of one
    /// call.
    ///
    /// The lease is taken from the guard rather than from [`LiveMcp`] so the
    /// borrow checker ends it before the guard drops. That is what stops the
    /// facts being rebuilt from a `runtime.servers` the lease had emptied.
    pub fn watched(&mut self) -> Option<WatchedLease<'_>> {
        self.live.as_mut().map(WatchedLease::over)
    }

    /// The runtime, read once and then opened for a call.
    ///
    /// This is what the five meta-tool forwards take. The scalars are read
    /// before the servers are moved into the lease, because reading them
    /// afterwards would read them off a runtime the lease had emptied.
    pub fn open(&mut self) -> Option<OpenMcp<'_>> {
        let live = self.live.as_mut()?;
        let at = RuntimeMoment::of(&live.runtime);
        let retiring = live.runtime.retiring();
        let transport: &mut trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime = &mut live.runtime;
        Some(OpenMcp {
            at,
            retiring,
            legacy_urls: LegacyRegistryLease::over(&mut transport.legacy_urls),
            watched: WatchedLease::from_parts(&mut transport.servers, &mut live.subscriptions),
        })
    }

    /// Takes the runtime out, leaving the session with none.
    pub fn take(&mut self) -> Option<LiveMcp> {
        self.live.take()
    }
}

impl Drop for McpGuard<'_> {
    fn drop(&mut self) {
        *self.facts.borrow_mut() = self.live.as_ref().map_or_else(McpFacts::default, McpFacts::of);
    }
}

/// A runtime opened for one call: where it stood, and its servers.
pub struct OpenMcp<'guard> {
    /// Where the runtime stood when the call took it.
    pub at: RuntimeMoment,
    /// The runtime's retirement flag, held as the `Arc` it is so a reference
    /// into it can be taken for the length of the call.
    pub retiring: Arc<AtomicBool>,
    /// The runtime's registry, shared only with callbacks of the guarded call.
    pub legacy_urls: LegacyRegistryLease<'guard>,
    /// The servers, until the call gives them back.
    pub watched: WatchedLease<'guard>,
}

/// `runtime.servers` and `subscriptions`, paired for the length of one call.
///
/// [`trogonai_harness_mcp::server_runtime::catalog_refresh::WatchedServer`] owns its
/// `McpServer` by value, so pairing moves both halves out of [`LiveMcp`] and
/// dropping the lease moves them back. Leaking a lease with
/// `std::mem::forget` would leave the session with no servers, which is why
/// nothing hands one out except [`McpGuard::watched`].
pub struct WatchedLease<'live> {
    servers: &'live mut Vec<trogonai_harness_mcp::server_runtime::server::McpServer>,
    subscriptions: &'live mut Vec<Option<SubscriptionState<'static>>>,
    watched: Vec<WatchedServer<'static>>,
}

impl<'live> WatchedLease<'live> {
    pub(crate) fn over(live: &'live mut LiveMcp) -> Self {
        Self::from_parts(&mut live.runtime.servers, &mut live.subscriptions)
    }

    fn from_parts(
        servers: &'live mut Vec<trogonai_harness_mcp::server_runtime::server::McpServer>,
        subscriptions: &'live mut Vec<Option<SubscriptionState<'static>>>,
    ) -> Self {
        let watched = WatchedServer::pair(std::mem::take(servers), std::mem::take(subscriptions));
        Self {
            servers,
            subscriptions,
            watched,
        }
    }
}

impl Deref for WatchedLease<'_> {
    type Target = [WatchedServer<'static>];

    fn deref(&self) -> &Self::Target {
        &self.watched
    }
}

impl DerefMut for WatchedLease<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.watched
    }
}

impl Drop for WatchedLease<'_> {
    fn drop(&mut self) {
        let (servers, subscriptions) = WatchedServer::unpair(std::mem::take(&mut self.watched));
        *self.servers = servers;
        *self.subscriptions = subscriptions;
    }
}

/// Restores the same runtime registry before the guard republishes its facts.
pub struct LegacyRegistryLease<'live> {
    original: &'live mut trogonai_harness_mcp::legacy_url_registry::LegacyUrlRegistry,
    shared: Rc<RefCell<trogonai_harness_mcp::legacy_url_registry::LegacyUrlRegistry>>,
}

impl<'live> LegacyRegistryLease<'live> {
    fn over(original: &'live mut trogonai_harness_mcp::legacy_url_registry::LegacyUrlRegistry) -> Self {
        Self {
            shared: Rc::new(RefCell::new(std::mem::take(original))),
            original,
        }
    }

    /// A handle to this call's lease, never a replacement registry.
    #[must_use]
    pub fn shared(&self) -> Rc<RefCell<trogonai_harness_mcp::legacy_url_registry::LegacyUrlRegistry>> {
        Rc::clone(&self.shared)
    }
}

impl Drop for LegacyRegistryLease<'_> {
    fn drop(&mut self) {
        *self.original = std::mem::take(&mut *self.shared.borrow_mut());
    }
}

#[cfg(test)]
mod tests;
