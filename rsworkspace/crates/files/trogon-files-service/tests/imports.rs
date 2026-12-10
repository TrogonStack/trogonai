//! The Files host, import worker and sweeper against a real NATS JetStream
//! server.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::StreamExt as _;
use tokio_util::sync::CancellationToken;
use trogon_decider_nats::JetStreamStore;
use trogon_decider_nats_server::{CommandEndpoint, PrincipalPrefix, SubjectPrefix, TenantPosition};
use trogon_decider_runtime::CommandId;
use trogon_files_domain::domain::{
    AbandonmentCause, AttemptNumber, ConnectionResourceName, DeclaredFile, DeliveryBudget, FetchFailureReason,
    FileImportId, ProviderFileRef, RequesterRef, SlackFileRef, TenantAccount,
};
use trogon_files_domain::{FileImportAuthorizer, FilesPrincipals};
use trogon_files_service::client::{CommandOutcome, FilesClient, ImportLookup};
use trogon_files_service::constants::FILES_SUBJECT_PREFIX;
use trogon_files_service::fetcher::{FakeFetcher, FetchedFile};
use trogon_files_service::host::FilesHost;
use trogon_files_service::reader::FileImportReader;
use trogon_files_service::redelivery::RedeliveryPolicy;
use trogon_files_service::subjects::FileImportSubjects;
use trogon_files_service::sweeper::Sweeper;
use trogon_files_service::worker::ImportWorker;
use trogon_files_service::{serve, topology, wire};
use trogon_identity_types::{PrincipalId, PrincipalKind};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::time::{EpochClock, SystemClock};
use trogonai_proto::files::imports::{FileImportStatusKind, v1alpha1};
use uuid::Uuid;

const TENANT: &str = "tenant-a";
const BOARD: &str = "board";
const WORKER: &str = "files-worker";
const SWEEPER: &str = "files-sweeper";
const WAIT: Duration = Duration::from_secs(20);

#[derive(Clone)]
struct MovableClock(Arc<Mutex<SystemTime>>);

impl MovableClock {
    fn now() -> Self {
        Self(Arc::new(Mutex::new(SystemTime::now())))
    }

    fn advance(&self, by: Duration) {
        let mut now = self.0.lock().unwrap();
        *now += by;
    }
}

impl EpochClock for MovableClock {
    fn system_time(&self) -> SystemTime {
        *self.0.lock().unwrap()
    }
}

struct Harness {
    _server: JetStreamTestServer,
    nats: async_nats::Client,
    files: topology::FilesTopology,
    policy: RedeliveryPolicy,
    shutdown: CancellationToken,
}

impl Harness {
    async fn start() -> Self {
        let server = JetStreamTestServer::start_with_atomic_batches().await;
        let nats = server.client().await;
        let js = async_nats::jetstream::new(nats.clone());
        let policy = RedeliveryPolicy::v1().unwrap();
        let files = topology::provision(&js, &policy).await.unwrap();
        let shutdown = CancellationToken::new();

        let subjects = FileImportSubjects::new().unwrap();
        let store = JetStreamStore::builder(js.clone(), files.events.clone(), files.snapshots.clone())
            .with_subject_resolver(subjects.clone());
        let host = FilesHost::new(
            CommandEndpoint::new(
                SubjectPrefix::new(FILES_SUBJECT_PREFIX).unwrap(),
                TenantPosition::Absent,
            )
            .unwrap(),
            store,
            FileImportReader::new(files.events.clone(), subjects),
            FileImportAuthorizer::new(FilesPrincipals {
                board: principal(BOARD),
                worker: principal(WORKER),
                sweeper: principal(SWEEPER),
            }),
            TenantAccount::new(TENANT).unwrap(),
        );
        let token = shutdown.clone();
        let serving = nats.clone();
        tokio::spawn(async move { serve::serve(serving, host, token.cancelled_owned()).await });
        nats.flush().await.unwrap();

        Self {
            _server: server,
            nats,
            files,
            policy,
            shutdown,
        }
    }

    fn client(&self, id: &str) -> FilesClient {
        let prefix = PrincipalPrefix::new(
            &SubjectPrefix::new(FILES_SUBJECT_PREFIX).unwrap(),
            PrincipalKind::Service,
            &principal(id),
        )
        .unwrap();
        FilesClient::new(self.nats.clone(), &prefix)
    }

    fn reader(&self) -> FileImportReader {
        FileImportReader::new(self.files.events.clone(), FileImportSubjects::new().unwrap())
    }

    async fn run_worker(&self, fetcher: FakeFetcher) {
        let consumer = topology::open_worker_consumer(&self.files, &self.policy).await.unwrap();
        let worker = Arc::new(ImportWorker::new(
            self.client(WORKER),
            self.reader(),
            self.files.objects.clone(),
            fetcher,
            self.policy.clone(),
            SystemClock,
        ));
        let token = self.shutdown.clone();
        tokio::spawn(async move { worker.run(consumer, token.cancelled_owned()).await });
    }

    async fn sweeper<C: EpochClock>(&self, clock: C) -> Sweeper<C> {
        let js = async_nats::jetstream::new(self.nats.clone());
        let opened = topology::open_sweeper(&js, &self.files, &self.policy).await.unwrap();
        Sweeper::new(
            self.client(SWEEPER),
            self.reader(),
            opened.worker,
            opened.sweep,
            opened.unstarted,
            self.files.objects.clone(),
            self.policy.clone(),
            clock,
        )
    }

    async fn import(&self, file_id: &str, declared_size: Option<u64>) -> FileImportId {
        let (file_import_id, outcome) = self.request_import(file_id, declared_size).await;
        assert!(matches!(outcome, CommandOutcome::Accepted { .. }), "{outcome:?}");
        file_import_id
    }

    /// Sends `ImportFile` under a fresh command id and returns the host's answer.
    async fn request_import(&self, file_id: &str, declared_size: Option<u64>) -> (FileImportId, CommandOutcome) {
        let provider_ref = ProviderFileRef::SlackFile(SlackFileRef::new("T0001", file_id, None).unwrap());
        let file_import_id = FileImportId::derive(&tenant(), &provider_ref);
        let command = v1alpha1::ImportFile {
            file_import_id: file_import_id.to_proto().into(),
            provider_ref: provider_ref.to_proto().into(),
            location_hint: buffa::MessageField::none(),
            declared: DeclaredFile::new("report.pdf", Some("application/pdf".to_owned()), declared_size)
                .unwrap()
                .to_proto()
                .into(),
            connection: ConnectionResourceName::new("project-a", "connection-a")
                .unwrap()
                .to_proto()
                .into(),
            requester_ref: requester().to_proto().into(),
        };
        let outcome = self
            .client(BOARD)
            .decide(&command, CommandId::new(Uuid::now_v7()), None)
            .await
            .unwrap();
        (file_import_id, outcome)
    }

    async fn lookup(&self, file_import_id: &FileImportId) -> v1alpha1::GetFileImportResponse {
        match self
            .client(BOARD)
            .get_file_import(file_import_id, &requester())
            .await
            .unwrap()
        {
            ImportLookup::Found(response) => response,
            other => panic!("GetFileImport answered {other:?}"),
        }
    }

    /// Polls `GetFileImport` until the import leaves pending.
    async fn settled(&self, file_import_id: &FileImportId) -> v1alpha1::GetFileImportResponse {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let response = self.lookup(file_import_id).await;
            if !matches!(status(&response), FileImportStatusKind::Pending(_)) {
                return response;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "import still pending: {response:?}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn object_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        let mut list = self.files.objects.list().await.unwrap();
        while let Some(info) = list.next().await {
            let info = info.unwrap();
            if !info.deleted {
                names.push(info.name);
            }
        }
        names.sort();
        names
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

fn principal(id: &str) -> PrincipalId {
    PrincipalId::new(id.to_owned()).unwrap()
}

fn tenant() -> TenantAccount {
    TenantAccount::new(TENANT).unwrap()
}

fn requester() -> RequesterRef {
    RequesterRef::new("board:thread-1").unwrap()
}

fn status(response: &v1alpha1::GetFileImportResponse) -> &FileImportStatusKind {
    response.status.kind.as_ref().expect("status kind")
}

fn served(bytes: &'static [u8]) -> FetchedFile {
    FetchedFile {
        bytes: Bytes::from_static(bytes),
        media_type: Some("application/pdf".to_owned()),
        announced_size: Some(bytes.len() as u64),
        announced_digest: None,
    }
}

#[tokio::test]
async fn an_import_is_pending_until_a_worker_takes_it() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0001", Some(4)).await;

    let response = harness.lookup(&file_import_id).await;

    assert_eq!(response.latest_attempt, 1);
    let FileImportStatusKind::Pending(pending) = status(&response) else {
        panic!("expected pending, got {response:?}");
    };
    assert!(!pending.started);
}

#[tokio::test]
async fn a_repeated_import_is_accepted_without_new_events() {
    let harness = Harness::start().await;
    let (file_import_id, first) = harness.request_import("F0007", Some(4)).await;
    let CommandOutcome::Accepted {
        stream_position: Some(position),
    } = first
    else {
        panic!("expected the first import to append, got {first:?}");
    };

    let (repeated_id, repeated) = harness.request_import("F0007", Some(4)).await;

    assert_eq!(repeated_id, file_import_id);
    let CommandOutcome::Accepted {
        stream_position: Some(unchanged),
    } = repeated
    else {
        panic!("expected the repeated import to be accepted, got {repeated:?}");
    };
    assert_eq!(unchanged, position);
    let loaded = harness.reader().load(&file_import_id).await.unwrap();
    assert_eq!(loaded.position, Some(position));
}

#[tokio::test]
async fn the_worker_stores_the_fetched_file() {
    let harness = Harness::start().await;
    let fetcher = FakeFetcher::new();
    let provider_ref = ProviderFileRef::SlackFile(SlackFileRef::new("T0001", "F0002", None).unwrap());
    fetcher.answer(&FileImportId::derive(&tenant(), &provider_ref), Ok(served(b"%PDF")));
    harness.run_worker(fetcher).await;

    let file_import_id = harness.import("F0002", Some(4)).await;
    let response = harness.settled(&file_import_id).await;

    let FileImportStatusKind::Stored(stored) = status(&response) else {
        panic!("expected stored, got {response:?}");
    };
    assert_eq!(stored.size, 4);
    let storage_ref = stored.claim_check.storage_ref.value.clone();
    assert!(
        storage_ref.starts_with(&format!("imports/{}/1/", file_import_id.as_str())),
        "{storage_ref}"
    );
    let mut object = harness.files.objects.get(&storage_ref).await.unwrap();
    let mut body = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut object, &mut body)
        .await
        .unwrap();
    assert_eq!(body, b"%PDF");
}

#[tokio::test]
async fn a_declared_size_over_the_cap_fails_without_fetching() {
    let harness = Harness::start().await;
    harness.run_worker(FakeFetcher::new()).await;

    let file_import_id = harness.import("F0003", Some(64 * 1024 * 1024)).await;
    let response = harness.settled(&file_import_id).await;

    let FileImportStatusKind::Failed(failed) = status(&response) else {
        panic!("expected failed, got {response:?}");
    };
    assert_eq!(failed.reason, FetchFailureReason::TooLarge.to_proto());
    assert!(harness.object_names().await.is_empty());
}

#[tokio::test]
async fn the_sweeper_abandons_a_started_attempt_past_its_deadline() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0004", Some(4)).await;
    let attempt = AttemptNumber::new(1).unwrap();
    let started = wire::start_attempt(
        &file_import_id,
        attempt,
        DateTime::<Utc>::from(SystemTime::now()),
        DeliveryBudget::new(Duration::from_secs(580)).unwrap(),
    )
    .unwrap();
    let outcome = harness.client(WORKER).send(&started).await.unwrap();
    assert!(matches!(outcome, CommandOutcome::Accepted { .. }), "{outcome:?}");

    let clock = MovableClock::now();
    let sweeper = harness.sweeper(clock.clone()).await;
    let early = sweeper.tick().await.unwrap();
    assert!(early.abandoned.is_empty(), "{early:?}");

    clock.advance(Duration::from_secs(3_600));
    let late = sweeper.tick().await.unwrap();

    assert_eq!(
        late.abandoned,
        vec![(file_import_id.as_str().to_owned(), 1, AbandonmentCause::DeadlinePassed)]
    );
    let response = harness.lookup(&file_import_id).await;
    let FileImportStatusKind::Failed(failed) = status(&response) else {
        panic!("expected failed, got {response:?}");
    };
    assert_eq!(failed.reason, FetchFailureReason::AttemptAbandoned.to_proto());
}

#[tokio::test]
async fn the_sweeper_deletes_only_objects_the_stream_proves_orphaned() {
    let harness = Harness::start().await;
    let fetcher = FakeFetcher::new();
    let provider_ref = ProviderFileRef::SlackFile(SlackFileRef::new("T0001", "F0005", None).unwrap());
    fetcher.answer(&FileImportId::derive(&tenant(), &provider_ref), Ok(served(b"%PDF")));
    harness.run_worker(fetcher).await;
    let file_import_id = harness.import("F0005", Some(4)).await;
    let response = harness.settled(&file_import_id).await;
    let FileImportStatusKind::Stored(stored) = status(&response) else {
        panic!("expected stored, got {response:?}");
    };
    let kept = stored.claim_check.storage_ref.value.clone();

    let orphan = format!("imports/{}/1/{}", file_import_id.as_str(), Uuid::now_v7());
    let never_imported = ProviderFileRef::SlackFile(SlackFileRef::new("T0001", "F0006", None).unwrap());
    let unknown = format!(
        "imports/{}/1/{}",
        FileImportId::derive(&tenant(), &never_imported).as_str(),
        Uuid::now_v7()
    );
    for name in [&orphan, &unknown] {
        harness
            .files
            .objects
            .put(name.as_str(), &mut &b"stray"[..])
            .await
            .unwrap();
    }

    let report = harness.sweeper(SystemClock).await.tick().await.unwrap();

    assert_eq!(report.deleted_objects, vec![orphan]);
    assert_eq!(report.retained_objects, vec![unknown.clone()]);
    let mut expected = vec![kept, unknown];
    expected.sort();
    assert_eq!(harness.object_names().await, expected);
}

#[tokio::test]
async fn reopening_the_topology_accepts_what_provisioning_created() {
    let harness = Harness::start().await;
    let js = async_nats::jetstream::new(harness.nats.clone());

    topology::provision(&js, &harness.policy).await.unwrap();
    let files = topology::open_files(&js).await.unwrap();
    topology::open_sweeper(&js, &files, &harness.policy).await.unwrap();
}
