//! What the running host holds. The modules that use these types give them
//! behaviour; this one stays below all of them.
use super::*;
use tokio_util::task::TaskTracker;

pub(super) struct Host {
    pub(super) origin: String,
    pub(super) home: PathBuf,
    pub(super) installation: Installation,
    pub(super) provider: ChatGpt,
    pub(super) simulated: bool,
    pub(super) tenant: TenantAccount,
    pub(super) person: SubjectPrincipal,
    pub(super) store: jetstream::kv::Store,
    pub(super) attempts: [Arc<Mutex<()>>; 2],
    pub(super) sessions: Mutex<HashMap<Binding, Arc<Mutex<Session>>>>,
    pub(super) storage: Option<storage::Storage>,
    pub(super) plans: [Mutex<Plan>; 2],
    /// Disposable containers still being removed. `Host::shutdown` waits for them.
    pub(super) removals: TaskTracker,
    pub(super) _bus: Option<TlsTestServer>,
}

#[derive(Default)]
pub(super) struct Slot {
    pub active: Option<Box<Connection>>,
    pub legacy_ledger: Option<(String, ledger::Ledger)>,
    pub approval: Option<approval::Request>,
    pub error: Option<&'static str>,
}

pub(super) struct Session {
    pub expires: Instant,
    pub pending: Option<Pending>,
    pub slots: [Slot; 2],
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Installation {
    pub(super) organization: String,
    pub(super) environment: String,
    pub(super) display_name: String,
    pub(super) slot: String,
    pub(super) host_id: String,
    pub(super) registration: Option<Registration>,
}

pub(super) enum Flow {
    Plan {
        account: Box<Account>,
        expected: Installation,
        _lease: OwnedMutexGuard<()>,
    },
    Router {
        state: String,
        verifier: Zeroizing<String>,
    },
}
pub(super) struct Pending {
    pub(super) index: usize,
    pub(super) deadline: Instant,
    pub(super) flow: Flow,
}
impl Pending {
    pub fn is_plan(&self) -> bool {
        matches!(&self.flow, Flow::Plan { .. })
    }
}

pub(super) enum Authorization {
    Plan(Grant),
    Router(SecretString),
}

pub(super) struct Connection {
    pub(super) id: String,
    pub(super) service: Managed,
    pub(super) broker: NativeBrokerFixture,
    pub(super) ledger: ledger::Ledger,
    pub(super) until: Instant,
    pub(super) link: Option<Link>,
    pub(super) removals: TaskTracker,
    /// The bus and the relay journal's restore server, when isolated.
    pub(super) servers: Option<[TlsTestServer; 2]>,
}

#[derive(Default)]
pub(super) struct Plan {
    pub(super) runtime: Slot,
    pub(super) ledger: Option<(String, ledger::Ledger)>,
}
