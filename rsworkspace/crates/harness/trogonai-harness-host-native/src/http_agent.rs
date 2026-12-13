//! The agent every native HTTP request runs on: its connectors poll, so a
//! request's cancellation and deadline interrupt a blocked socket.

use std::cell::RefCell;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use ureq::unversioned::resolver::DefaultResolver;
use ureq::unversioned::transport::time::Duration as TransportDuration;
use ureq::unversioned::transport::{
    Buffers, ConnectProxyConnector, ConnectionDetails, Connector, DefaultConnector, Either, NextTimeout,
    RustlsConnector, TcpConnector, Transport,
};

mod constants;
use constants::CANCELLATION_POLL;

#[derive(Debug, Default)]
pub(crate) struct RequestCancellation {
    pub(crate) aborted: AtomicBool,
    pub(crate) worker: OnceLock<std::thread::Thread>,
    pub(crate) deadline: OnceLock<Instant>,
}

impl RequestCancellation {
    pub(crate) fn abort(&self) {
        self.aborted.store(true, Ordering::Release);
        if let Some(worker) = self.worker.get() {
            worker.unpark();
        }
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        if self.aborted.load(Ordering::Acquire) {
            Some(Instant::now())
        } else {
            self.deadline.get().copied()
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum DeadlineReason {
    Timeout(ureq::Timeout),
    Cancelled,
}

#[derive(Clone, Copy, Debug)]
struct ReadDeadline {
    at: Instant,
    reason: DeadlineReason,
}

impl ReadDeadline {
    fn from_timeout(timeout: NextTimeout) -> Option<Self> {
        match timeout.after {
            TransportDuration::Exact(after) => Some(Self {
                at: Instant::now() + after,
                reason: DeadlineReason::Timeout(timeout.reason),
            }),
            TransportDuration::NotHappening => None,
        }
    }

    fn error(self) -> ureq::Error {
        match self.reason {
            DeadlineReason::Timeout(reason) => ureq::Error::Timeout(reason),
            DeadlineReason::Cancelled => {
                ureq::Error::Io(io::Error::new(io::ErrorKind::ConnectionAborted, "request cancelled"))
            }
        }
    }
}

fn earliest(left: Option<ReadDeadline>, right: Option<ReadDeadline>) -> Option<ReadDeadline> {
    match (left, right) {
        (Some(left), Some(right)) => Some(if left.at <= right.at { left } else { right }),
        (left, right) => left.or(right),
    }
}

#[derive(Default)]
struct WorkerContext {
    request: Option<Arc<RequestCancellation>>,
    operation: Option<ReadDeadline>,
}

thread_local! {
    // A pooled socket never retains the cancellation state of its previous borrower.
    static WORKER_CONTEXT: RefCell<WorkerContext> = RefCell::new(WorkerContext::default());
}

pub(crate) struct RequestScope(WorkerContext);

impl RequestScope {
    pub(crate) fn enter(request: Arc<RequestCancellation>) -> Self {
        Self(WORKER_CONTEXT.replace(WorkerContext {
            request: Some(request),
            operation: None,
        }))
    }
}

impl Drop for RequestScope {
    fn drop(&mut self) {
        WORKER_CONTEXT.replace(std::mem::take(&mut self.0));
    }
}

struct OperationScope(Option<ReadDeadline>);

impl OperationScope {
    fn enter(timeout: NextTimeout) -> Self {
        WORKER_CONTEXT.with_borrow_mut(|context| {
            let previous = context.operation;
            context.operation = earliest(previous, ReadDeadline::from_timeout(timeout));
            Self(previous)
        })
    }
}

impl Drop for OperationScope {
    fn drop(&mut self) {
        WORKER_CONTEXT.with_borrow_mut(|context| context.operation = self.0);
    }
}

fn read_deadline(local: Option<ReadDeadline>) -> Option<ReadDeadline> {
    WORKER_CONTEXT.with_borrow(|context| {
        let cancelled = context
            .request
            .as_ref()
            .and_then(|request| request.deadline())
            .map(|at| ReadDeadline {
                at,
                reason: DeadlineReason::Cancelled,
            });
        earliest(earliest(local, context.operation), cancelled)
    })
}

#[derive(Debug)]
struct PollingTransport<T> {
    inner: T,
    failed: bool,
}

impl<T: Transport> Transport for PollingTransport<T> {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.inner.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        // Retrying a timed-out write could duplicate a partially delivered request.
        self.inner.transmit_output(amount, timeout)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        // This layer slices the read into cancellation polls, so it applies the
        // per-read cap once here and hands the inner transport plain slices.
        let timeout = timeout.for_read();
        let local = ReadDeadline::from_timeout(timeout);
        loop {
            let deadline = read_deadline(local);
            let remaining = deadline.map(|deadline| deadline.at.saturating_duration_since(Instant::now()));
            if let Some(expired) = deadline.filter(|_| remaining == Some(Duration::ZERO)) {
                self.failed = true;
                return Err(expired.error());
            }
            let poll = remaining.map_or(CANCELLATION_POLL, |after| after.min(CANCELLATION_POLL));
            let result = self.inner.await_input(NextTimeout {
                after: TransportDuration::Exact(poll),
                reason: timeout.reason,
                ..NextTimeout::default()
            });
            if let Some(deadline) = read_deadline(local)
                && Instant::now() >= deadline.at
            {
                self.failed = true;
                return Err(deadline.error());
            }
            match result {
                Err(ureq::Error::Timeout(_)) => {}
                result => return result,
            }
        }
    }

    fn is_open(&mut self) -> bool {
        !self.failed && self.inner.is_open()
    }

    fn is_tls(&self) -> bool {
        self.inner.is_tls()
    }
}

#[derive(Debug, Default)]
struct PollingTcpConnector;

impl<In: Transport> Connector<In> for PollingTcpConnector {
    type Out = Either<In, PollingTransport<<TcpConnector as Connector<()>>::Out>>;

    fn connect(&self, details: &ConnectionDetails<'_>, chained: Option<In>) -> Result<Option<Self::Out>, ureq::Error> {
        if let Some(existing) = chained {
            // CONNECT already wrapped the proxy's raw TCP through this same chain.
            return Ok(Some(Either::A(existing)));
        }
        TcpConnector::default()
            .connect(details, None::<()>)
            .map(|transport| transport.map(|inner| Either::B(PollingTransport { inner, failed: false })))
    }
}

#[derive(Debug)]
struct OperationTransport<T>(T);

impl<T: Transport> Transport for OperationTransport<T> {
    fn buffers(&mut self) -> &mut dyn Buffers {
        self.0.buffers()
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), ureq::Error> {
        let _scope = OperationScope::enter(timeout);
        self.0.transmit_output(amount, timeout)
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, ureq::Error> {
        // TLS may read many encrypted fragments before returning one plaintext byte.
        let _scope = OperationScope::enter(timeout);
        self.0.await_input(timeout)
    }

    fn is_open(&mut self) -> bool {
        self.0.is_open()
    }

    fn is_tls(&self) -> bool {
        self.0.is_tls()
    }
}

#[derive(Debug)]
struct RequestConnector<C> {
    inner: C,
    fallback: DefaultConnector,
}

impl<C: Connector<()>> Connector<()> for RequestConnector<C> {
    type Out = Box<dyn Transport>;

    fn connect(&self, details: &ConnectionDetails<'_>, chained: Option<()>) -> Result<Option<Self::Out>, ureq::Error> {
        let unsupported_proxy = details
            .config
            .proxy()
            .is_some_and(|proxy| !matches!(proxy.protocol(), ureq::ProxyProtocol::Http | ureq::ProxyProtocol::Https));
        if unsupported_proxy || details.config.tls_config().provider() != ureq::tls::TlsProvider::Rustls {
            return self.fallback.connect(details, chained);
        }
        let _scope = OperationScope::enter(details.timeout);
        self.inner
            .connect(details, chained)
            .map(|transport| transport.map(|transport| OperationTransport(transport).boxed()))
    }
}

pub(crate) fn cancellable_agent(config: ureq::config::Config) -> ureq::Agent {
    let inner = ().chain(ConnectProxyConnector::default()).chain(PollingTcpConnector).chain(RustlsConnector::default());
    ureq::Agent::with_parts(
        config,
        RequestConnector {
            inner,
            fallback: DefaultConnector::default(),
        },
        DefaultResolver::default(),
    )
}
