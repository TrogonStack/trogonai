//! NATS for board tests, through the shared `trogon_nats::test_support` fixtures.
//!
//! Tests in one process share one NATS container, and every [`Server::start`] leases one of its accounts. The board
//! names its streams and buckets itself (`BOARD_EVENTS`, `board-snapshots`), so two tests on one account would
//! see each other's data; an account is a separate JetStream and subject space, and a lease keeps it to one
//! test at a time. A lease wipes the account's streams before it hands the account out again.
//!
//! Dropping a shared [`Server`] does NOT stop the broker; it only hands the account back. A test that needs a
//! broker to be gone (a peer outage) must use [`Server::start_dedicated`], whose drop removes the container.
//!
//! A test that has to see its data survive a broker restart uses [`Server::start_restartable`], which gets a
//! container of its own because restarting the shared one would pull the server out from under other tests.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used, dead_code)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_nats::jetstream;
use futures_util::TryStreamExt;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use trogon_nats::test_support::{CoreTestServer, RestartableTestServer};

/// For a container a board test starts outside these fixtures, so it goes with the test process too. The test
/// binaries that include this file by path do not all use it.
#[allow(unused_imports)]
pub use trogon_nats::test_support::process_lifeline;

/// More accounts than a test run can hold at once: test threads times the servers one test starts.
const ACCOUNTS: usize = 128;
const PASSWORD: &str = "board-test";
const READY_TIMEOUT: Duration = Duration::from_secs(15);

/// The container lives while a test holds a lease and goes with the last one. A test binary that runs its
/// tests on threads shares it; a runner that gives every test its own process (nextest) starts and removes one
/// per test. Holding it in a `static` for good would never run its drop, and a normal exit leaves the
/// container behind because the watchdog only answers signals.
/// A process that aborts or is killed runs no drop at all; the fixture's process lifeline takes the container
/// down with it then.
static SHARED: tokio::sync::Mutex<Weak<Shared>> = tokio::sync::Mutex::const_new(Weak::new());

struct Shared {
    _server: CoreTestServer,
    address: String,
    free: Mutex<Vec<usize>>,
    used: Vec<AtomicBool>,
    permits: Arc<Semaphore>,
}

fn user(account: usize) -> String {
    format!("board-test-{account}")
}

fn configuration() -> String {
    let accounts: String = (0..ACCOUNTS)
        .map(|account| {
            format!(
                "A{account} {{ jetstream: enabled, users: [{{user: \"{}\", password: \"{PASSWORD}\"}}] }}\n",
                user(account)
            )
        })
        .collect();
    format!("jetstream: enabled\naccounts {{\n{accounts}}}\n")
}

async fn connect(address: &str, account: usize) -> async_nats::Client {
    async_nats::ConnectOptions::with_user_and_password(user(account), PASSWORD.to_owned())
        .connect(address)
        .await
        .expect("connect to the shared NATS container")
}

async fn shared() -> Arc<Shared> {
    let mut current = SHARED.lock().await;
    if let Some(shared) = current.upgrade() {
        return shared;
    }
    let server = Box::pin(CoreTestServer::start_with_config(&configuration())).await;
    let shared = Arc::new(Shared {
        address: server.address().to_owned(),
        _server: server,
        free: Mutex::new((0..ACCOUNTS).rev().collect()),
        used: (0..ACCOUNTS).map(|_| AtomicBool::new(false)).collect(),
        permits: Arc::new(Semaphore::new(ACCOUNTS)),
    });
    *current = Arc::downgrade(&shared);
    shared
}

/// One account of the shared container, held by one test until it drops.
struct Lease {
    shared: Arc<Shared>,
    account: usize,
    _permit: OwnedSemaphorePermit,
}

impl Lease {
    async fn take() -> (Self, async_nats::Client) {
        let shared = shared().await;
        let permit = shared
            .permits
            .clone()
            .acquire_owned()
            .await
            .expect("the account semaphore is never closed");
        let account = shared
            .free
            .lock()
            .unwrap()
            .pop()
            .expect("a permit stands for a free account");
        // The lease exists before anything can panic or be cancelled, so its drop gives the account back.
        let lease = Self {
            shared,
            account,
            _permit: permit,
        };
        let client = connect(&lease.shared.address, account).await;
        // Marked used only once connected: a failed connect leaves the slot as it was, and a failed wipe
        // leaves it marked, so the next lease wipes again.
        if lease.shared.used[account].load(Ordering::SeqCst) {
            wipe(&client).await;
        }
        lease.shared.used[account].store(true, Ordering::SeqCst);
        (lease, client)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.shared.free.lock().unwrap().push(self.account);
    }
}

/// Deletes every stream, which takes the buckets and consumers built on them along.
async fn wipe(client: &async_nats::Client) {
    let context = jetstream::new(client.clone());
    let names: Vec<String> = context
        .stream_names()
        .try_collect()
        .await
        .expect("list the account's streams");
    for name in names {
        context
            .delete_stream(name)
            .await
            .expect("delete a stream of the previous test");
    }
}

enum Backing {
    Shared(Lease),
    Restartable(Box<RestartableTestServer>),
}

pub struct Server {
    backing: Backing,
    context: jetstream::Context,
}

impl Server {
    /// A server no other test uses at the same time, empty of streams.
    pub async fn start() -> Self {
        // Boxed so the container startup future stays off the stack of a test that is already deep.
        let (lease, client) = Box::pin(Lease::take()).await;
        Self {
            backing: Backing::Shared(lease),
            context: jetstream::new(client),
        }
    }

    /// A server in a container of its own. Dropping it stops and removes the broker, so use it, and not
    /// [`Self::start`], for a test that simulates an outage by dropping a server. Check it with
    /// [`accepts_connections`].
    pub async fn start_dedicated() -> Self {
        Self::start_restartable().await
    }

    /// A server in a container of its own, for a test that calls [`Self::restart`].
    pub async fn start_restartable() -> Self {
        let server = Box::pin(RestartableTestServer::start_with_jetstream()).await;
        let context = jetstream::new(reconnect(server.address()).await);
        Self {
            backing: Backing::Restartable(Box::new(server)),
            context,
        }
    }

    /// Stops the broker and starts it again with what its streams held. Only a server from
    /// [`Self::start_restartable`] can do that.
    #[allow(dead_code)]
    pub async fn restart(self) -> Self {
        let Self { backing, context } = self;
        drop(context);
        let Backing::Restartable(server) = backing else {
            panic!("restart needs Server::start_restartable; the shared container cannot be restarted");
        };
        server.stop().await;
        server.restart().await;
        let context = jetstream::new(reconnect(server.address()).await);
        Self {
            backing: Backing::Restartable(server),
            context,
        }
    }

    pub async fn jetstream(&self) -> jetstream::Context {
        self.context.clone()
    }

    /// The `host:port` of the broker. For a shared server it is the address every lease shares.
    pub fn address(&self) -> String {
        match &self.backing {
            Backing::Shared(lease) => lease.shared.address.clone(),
            Backing::Restartable(server) => server.address().to_owned(),
        }
    }
}

/// Whether something still accepts TCP connections at `address`, whatever the credentials.
pub async fn accepts_connections(address: &str) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_secs(2), tokio::net::TcpStream::connect(address)).await,
        Ok(Ok(_))
    )
}

/// The port answers before JetStream does after a restart, so wait for the account API.
async fn reconnect(address: &str) -> async_nats::Client {
    tokio::time::timeout(READY_TIMEOUT, async {
        loop {
            if let Ok(client) = async_nats::connect(address).await
                && jetstream::new(client.clone()).query_account().await.is_ok()
            {
                break client;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the restarted NATS container serves JetStream")
}
