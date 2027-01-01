//! The Files host, import worker and sweeper against a real NATS JetStream
//! server.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_nats::HeaderMap;
use async_nats::jetstream::object_store::{self, ObjectStore};
use buffa::{Message as _, MessageName as _};
use bytes::Bytes;
use chrono::{DateTime, Utc};
use futures::StreamExt as _;
use tokio_util::sync::CancellationToken;
use trogon_decider_nats::JetStreamStore;
use trogon_decider_nats_server::{CommandEndpoint, PrincipalPrefix, SubjectPrefix, TenantPosition, find_detail};
use trogon_decider_runtime::{CommandId, SnapshotCadence};
use trogon_files_domain::domain::RecordableFailureReason;
use trogon_files_domain::domain::{
    AbandonmentCause, AttemptNumber, ClaimCheck, ConnectionResourceName, DeclaredFile, DeliveryBudget, DeliveryNonce,
    FetchFailureReason, FileImportId, ProviderFileRef, RequesterRef, Sha256Digest, SlackFileRef, StorageLocator,
    TenantAccount,
};
use trogon_files_domain::{FileImportAuthorizer, FilesPrincipals};
use trogon_files_service::client::{CommandOutcome, FilesClient, ImportLookup};
use trogon_files_service::constants::{
    FILES_EVENT_SUBJECT_PREFIX, FILES_EVENTS_STREAM, FILES_LAST_DELIVERY_BUCKET, FILES_SUBJECT_PREFIX,
    FILES_WORKER_CONSUMER, MAX_DELIVER, SWEEP_OPEN_KEY_PREFIX,
};
use trogon_files_service::fetcher::{FakeFetcher, FetchError, FetchRequest, FetchedFile, Fetcher};
use trogon_files_service::host::FilesHost;
use trogon_files_service::last_delivery::{self, ConsumerIncarnation, LastDelivery};
use trogon_files_service::reader::FileImportReader;
use trogon_files_service::redelivery::RedeliveryPolicy;
use trogon_files_service::subjects::FileImportSubjects;
use trogon_files_service::sweeper::{AdvisoryOutcome, SweepError, Sweeper};
use trogon_files_service::topology::{ConsumerDrift, TopologyError};
use trogon_files_service::worker::{Delivery, Disposition, Handled, ImportWorker};
use trogon_files_service::{serve, topology, wire};
use trogon_identity_types::{PrincipalId, PrincipalKind};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::time::{EpochClock, SystemClock};
use trogonai_base_proto::google::rpc::{Code, ErrorInfo, Status};
use trogonai_files_proto::imports::{FileImportStatusKind, v1alpha1};
use uuid::Uuid;

const TENANT: &str = "tenant-a";
const BOARD: &str = "board";
const WORKER: &str = "files-worker";
const SWEEPER: &str = "files-sweeper";
const WAIT: Duration = Duration::from_secs(20);
const LAST: u64 = MAX_DELIVER as u64;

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
        let endpoint = CommandEndpoint::new(
            SubjectPrefix::new(FILES_SUBJECT_PREFIX).unwrap(),
            TenantPosition::Absent,
        )
        .unwrap();
        let query_endpoint = FilesHost::query_endpoint_for(&endpoint).unwrap();
        let host = FilesHost::new(
            endpoint,
            query_endpoint,
            store,
            FileImportReader::new(files.events.clone(), subjects),
            FileImportAuthorizer::new(FilesPrincipals {
                board: principal(BOARD),
                worker: principal(WORKER),
                sweeper: principal(SWEEPER),
            }),
            TenantAccount::new(TENANT).unwrap(),
            SnapshotCadence::every_events(32),
        );
        let token = shutdown.clone();
        let serving = nats.clone();
        let files_server = serve::FilesServer::bind(serving, host).await.unwrap();
        tokio::spawn(files_server.run(token.cancelled_owned()));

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

    fn js(&self) -> async_nats::jetstream::Context {
        async_nats::jetstream::new(self.nats.clone())
    }

    async fn run_worker(&self, fetcher: FakeFetcher) {
        let opened = topology::open_worker(&self.js(), &self.files, &self.policy, ConsumerDrift::Refuse)
            .await
            .unwrap();
        let worker = Arc::new(self.worker_with(fetcher, self.files.objects.clone(), WORKER).await);
        let token = self.shutdown.clone();
        tokio::spawn(async move { worker.run(opened.consumer, token.cancelled_owned()).await });
    }

    /// A worker that is not pulling, for driving single deliveries.
    async fn worker_with<F: Fetcher>(
        &self,
        fetcher: F,
        objects: ObjectStore,
        principal: &str,
    ) -> ImportWorker<F, SystemClock> {
        let opened = topology::open_worker(&self.js(), &self.files, &self.policy, ConsumerDrift::Refuse)
            .await
            .unwrap();
        ImportWorker::new(
            self.client(principal),
            self.reader(),
            objects,
            opened.last_deliveries,
            fetcher,
            self.policy.clone(),
            SystemClock,
        )
    }

    async fn sweeper<C: EpochClock>(&self, clock: C) -> Sweeper<C> {
        let opened = topology::open_sweeper(&self.js(), &self.files, &self.policy, ConsumerDrift::Refuse)
            .await
            .unwrap();
        Sweeper::new(
            self.client(SWEEPER),
            self.reader(),
            &opened,
            self.files.objects.clone(),
            self.policy.clone(),
            clock,
        )
    }

    async fn last_deliveries(&self) -> async_nats::jetstream::kv::Store {
        topology::open_worker(&self.js(), &self.files, &self.policy, ConsumerDrift::Refuse)
            .await
            .unwrap()
            .last_deliveries
    }

    /// The event that opened the import's first attempt.
    async fn opening(&self, file_import_id: &FileImportId) -> Opening {
        let events = self.files.events.clone();
        let last = events.clone().info().await.unwrap().state.last_sequence;
        for sequence in 1..=last {
            let message = events.get_raw_message(sequence).await.unwrap();
            let Ok(id) = FileImportSubjects::new()
                .unwrap()
                .file_import_id(message.subject.as_str())
            else {
                continue;
            };
            if id != *file_import_id {
                continue;
            }
            if let Ok(trogon_files_service::lifecycle::AttemptEvent::Opened(_)) =
                trogon_files_service::lifecycle::AttemptEvent::read(Some(&message.headers), &message.payload)
            {
                return Opening {
                    sequence,
                    subject: message.subject.to_string(),
                    headers: message.headers,
                    payload: message.payload,
                };
            }
        }
        panic!("no opening event for {file_import_id}");
    }

    /// Hands one delivery of the import's opening event to `worker`.
    async fn deliver<F: Fetcher>(
        &self,
        worker: &ImportWorker<F, SystemClock>,
        file_import_id: &FileImportId,
        delivery: Delivery,
    ) -> Disposition {
        let opening = self.opening(file_import_id).await;
        worker
            .handle(&opening.subject, Some(&opening.headers), &opening.payload, delivery)
            .await
    }

    /// Pulls the next worker delivery without settling it, the way a worker
    /// that took a message and then died leaves it.
    /// The live worker consumer, as deliveries and records name it.
    async fn worker_incarnation(&self) -> ConsumerIncarnation {
        let mut consumer: async_nats::jetstream::consumer::PullConsumer =
            self.files.events.get_consumer(FILES_WORKER_CONSUMER).await.unwrap();
        ConsumerIncarnation::of(consumer.info().await.unwrap())
    }

    /// A delivery the live worker consumer made.
    async fn delivery(&self, delivered: u64) -> Delivery {
        Delivery {
            consumer: self.worker_incarnation().await,
            delivered,
            consumer_seq: CONSUMER_SEQ,
            work_deadline: tokio::time::Instant::now() + Duration::from_secs(30),
        }
    }

    /// The record of the live worker consumer's last delivery.
    async fn last_delivery_record(&self) -> LastDelivery {
        LastDelivery {
            consumer: self.worker_incarnation().await,
            delivered: LAST,
            consumer_seq: CONSUMER_SEQ,
        }
    }

    async fn take_worker_delivery(&self) {
        let consumer: async_nats::jetstream::consumer::PullConsumer =
            self.files.events.get_consumer(FILES_WORKER_CONSUMER).await.unwrap();
        let mut batch = consumer.fetch().max_messages(1).messages().await.unwrap();
        batch.next().await.expect("a delivery").unwrap();
    }

    async fn import(&self, file_id: &str, declared_size: Option<u64>) -> FileImportId {
        let (file_import_id, outcome) = self.request_import(file_id, declared_size).await;
        assert!(matches!(outcome, CommandOutcome::Accepted { .. }), "{outcome:?}");
        file_import_id
    }

    /// Sends `ImportFile` under a fresh command id and returns the host's answer.
    async fn request_import(&self, file_id: &str, declared_size: Option<u64>) -> (FileImportId, CommandOutcome) {
        self.request_import_as(file_id, declared_size, &requester(), &connection("connection-a"))
            .await
    }

    async fn request_import_as(
        &self,
        file_id: &str,
        declared_size: Option<u64>,
        requester: &RequesterRef,
        connection: &ConnectionResourceName,
    ) -> (FileImportId, CommandOutcome) {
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
            connection: connection.to_proto().into(),
            requester_ref: requester.to_proto().into(),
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

    async fn lookup_as(
        &self,
        principal: &str,
        file_import_id: &FileImportId,
        requester: &RequesterRef,
    ) -> ImportLookup {
        self.client(principal)
            .get_file_import(file_import_id, requester)
            .await
            .unwrap()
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

struct Opening {
    sequence: u64,
    subject: String,
    headers: HeaderMap,
    payload: Bytes,
}

/// A fetcher that never answers, as a provider that hangs.
struct HangingFetcher;

impl Fetcher for HangingFetcher {
    fn fetch(&self, _: &FetchRequest) -> impl Future<Output = Result<FetchedFile, FetchError>> + Send {
        std::future::pending()
    }
}

/// A fetcher that closes the attempt with a failure before serving it, so the
/// worker's stored outcome arrives after another one.
struct ClosingFetcher(FilesClient);

impl Fetcher for ClosingFetcher {
    fn fetch(&self, request: &FetchRequest) -> impl Future<Output = Result<FetchedFile, FetchError>> + Send {
        let client = self.0.clone();
        let file_import_id = request.file_import_id.clone();
        async move {
            let failure = wire::record_failure(
                &file_import_id,
                AttemptNumber::new(1).unwrap(),
                recordable(FetchFailureReason::NotFound),
                None,
            );
            let outcome = client.send(&failure).await.unwrap();
            assert!(matches!(outcome, CommandOutcome::Accepted { .. }), "{outcome:?}");
            Ok(served(b"%PDF"))
        }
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

fn connection(name: &str) -> ConnectionResourceName {
    ConnectionResourceName::new("project-a", name).unwrap()
}

fn status(response: &v1alpha1::GetFileImportResponse) -> &FileImportStatusKind {
    response.status.kind.as_ref().expect("status kind")
}

fn recordable(reason: FetchFailureReason) -> RecordableFailureReason {
    RecordableFailureReason::new(reason).unwrap()
}

fn transient() -> FetchError {
    FetchError::Transient {
        reason: recordable(FetchFailureReason::ProviderUnavailable),
        detail: "provider timed out".to_owned(),
    }
}

/// The tests pull one worker delivery at most, so a delivery is the worker
/// consumer's first.
const CONSUMER_SEQ: u64 = 1;

fn file_import_id(file_id: &str) -> FileImportId {
    let provider_ref = ProviderFileRef::SlackFile(SlackFileRef::new("T0001", file_id, None).unwrap());
    FileImportId::derive(&tenant(), &provider_ref)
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
async fn only_the_board_principal_may_read_an_import() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0100", Some(4)).await;

    let ImportLookup::Fault(status) = harness.lookup_as(WORKER, &file_import_id, &requester()).await else {
        panic!("the Files worker must not read an import through GetFileImport");
    };

    assert_eq!(status.code, Code::PERMISSION_DENIED as i32);
    let info = find_detail::<ErrorInfo>(&status).expect("an ErrorInfo");
    assert_eq!(info.reason, "PRINCIPAL_UNAUTHORIZED");
}

#[tokio::test]
async fn a_requester_outside_the_set_is_not_found() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0101", Some(4)).await;
    let other = RequesterRef::new("board:thread-2").unwrap();

    assert_eq!(
        harness.lookup_as(BOARD, &file_import_id, &other).await,
        ImportLookup::NotFound
    );
}

#[tokio::test]
async fn a_malformed_query_payload_is_an_invalid_request() {
    let harness = Harness::start().await;
    let subject = format!("{FILES_SUBJECT_PREFIX}.service.{BOARD}.FileImportService.GetFileImport");

    let message = harness
        .nats
        .request(subject, Bytes::from_static(b"\xff"))
        .await
        .unwrap();

    let status = Status::decode_from_slice(&message.payload).expect("one complete Status");
    assert_eq!(status.code, Code::INVALID_ARGUMENT as i32);
    let info = find_detail::<ErrorInfo>(&status).expect("an ErrorInfo");
    assert_eq!(info.reason, "QUERY_REQUEST_MALFORMED");
}

#[tokio::test]
async fn a_files_stream_that_permits_direct_reads_is_refused() {
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = async_nats::jetstream::new(server.client().await);
    js.create_stream(async_nats::jetstream::stream::Config {
        name: FILES_EVENTS_STREAM.to_owned(),
        subjects: vec![format!("{FILES_EVENT_SUBJECT_PREFIX}.>")],
        allow_atomic_publish: true,
        allow_direct: true,
        ..Default::default()
    })
    .await
    .unwrap();
    let policy = RedeliveryPolicy::v1().unwrap();

    let Err(error) = topology::provision(&js, &policy).await else {
        panic!("a stream that permits direct reads must not open");
    };

    assert!(
        matches!(
            error,
            TopologyError::DirectReadsEnabled {
                allow_direct: true,
                mirror_direct: false,
                ..
            }
        ),
        "{error}"
    );
}

#[tokio::test]
async fn a_shared_requester_reads_the_import_at_the_streams_current_position() {
    let harness = Harness::start().await;
    let first = requester();
    let second = RequesterRef::new("board:thread-2").unwrap();
    let (file_import_id, _) = harness
        .request_import_as("F0102", Some(4), &first, &connection("connection-a"))
        .await;

    let (_, shared) = harness
        .request_import_as("F0102", Some(4), &second, &connection("connection-a"))
        .await;
    assert!(matches!(shared, CommandOutcome::Accepted { .. }), "{shared:?}");
    let ImportLookup::Found(response) = harness.lookup_as(BOARD, &file_import_id, &second).await else {
        panic!("the requester the second ImportFile just added must be in the set");
    };

    assert_eq!(response.latest_attempt, 1);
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
    topology::open_worker(&js, &files, &harness.policy, ConsumerDrift::Refuse)
        .await
        .unwrap();
    topology::open_sweeper(&js, &files, &harness.policy, ConsumerDrift::Refuse)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_drifted_worker_consumer_is_refused_until_provisioning_updates_it() {
    let harness = Harness::start().await;
    let js = harness.js();
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        harness.files.events.get_consumer(FILES_WORKER_CONSUMER).await.unwrap();
    let mut drifted = consumer.cached_info().config.clone();
    drifted.max_deliver = 9;
    harness.files.events.update_consumer(drifted).await.unwrap();

    let refused = topology::open_worker(&js, &harness.files, &harness.policy, ConsumerDrift::Refuse).await;
    let refused_sweeper = topology::open_sweeper(&js, &harness.files, &harness.policy, ConsumerDrift::Refuse).await;

    assert!(
        matches!(
            refused,
            Err(TopologyError::ConsumerDrifted {
                field: "max_deliver",
                ..
            })
        ),
        "{:?}",
        refused.err()
    );
    assert!(
        matches!(
            refused_sweeper,
            Err(TopologyError::ConsumerDrifted {
                field: "max_deliver",
                ..
            })
        ),
        "{:?}",
        refused_sweeper.err()
    );
    topology::provision(&js, &harness.policy).await.unwrap();
    topology::open_worker(&js, &harness.files, &harness.policy, ConsumerDrift::Refuse)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_headers_only_worker_consumer_is_refused_until_provisioning_updates_it() {
    let harness = Harness::start().await;
    let js = harness.js();
    let consumer: async_nats::jetstream::consumer::PullConsumer =
        harness.files.events.get_consumer(FILES_WORKER_CONSUMER).await.unwrap();
    let mut drifted = consumer.cached_info().config.clone();
    drifted.headers_only = true;
    harness.files.events.update_consumer(drifted).await.unwrap();

    let refused = topology::open_worker(&js, &harness.files, &harness.policy, ConsumerDrift::Refuse).await;

    assert!(
        matches!(
            refused,
            Err(TopologyError::ConsumerDrifted {
                field: "headers_only",
                ..
            })
        ),
        "{:?}",
        refused.err()
    );
    topology::provision(&js, &harness.policy).await.unwrap();
    topology::open_worker(&js, &harness.files, &harness.policy, ConsumerDrift::Refuse)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_worker_consumer_with_another_deliver_policy_must_be_recreated() {
    let harness = Harness::start().await;
    let js = harness.js();
    harness
        .files
        .events
        .delete_consumer(FILES_WORKER_CONSUMER)
        .await
        .unwrap();
    let mut drifted = topology::worker_consumer_config(&harness.policy);
    drifted.deliver_policy = async_nats::jetstream::consumer::DeliverPolicy::New;
    harness.files.events.create_consumer(drifted).await.unwrap();

    let provisioned = topology::provision(&js, &harness.policy).await;

    assert!(
        matches!(
            provisioned,
            Err(TopologyError::ConsumerNeedsRecreate {
                field: "deliver_policy",
                ..
            })
        ),
        "{:?}",
        provisioned.err()
    );
}

#[tokio::test]
async fn an_expiring_last_delivery_bucket_is_refused_until_provisioning_keeps_its_records() {
    let harness = Harness::start().await;
    let js = harness.js();
    let mut stream = js.get_stream(format!("KV_{FILES_LAST_DELIVERY_BUCKET}")).await.unwrap();
    let mut config = stream.info().await.unwrap().config.clone();
    config.max_age = Duration::from_secs(3600);
    js.update_stream(&config).await.unwrap();

    let refused = topology::open_worker(&js, &harness.files, &harness.policy, ConsumerDrift::Refuse).await;

    assert!(
        matches!(refused, Err(TopologyError::RecordsExpire { .. })),
        "{:?}",
        refused.err()
    );
    topology::provision(&js, &harness.policy).await.unwrap();
    topology::open_worker(&js, &harness.files, &harness.policy, ConsumerDrift::Refuse)
        .await
        .unwrap();
}

#[tokio::test]
async fn only_the_worker_receives_the_foreign_storage_ref_refusal() {
    let harness = Harness::start().await;
    let import = harness.import("F0010", Some(4)).await;
    let other = StorageLocator::for_delivery(
        &file_import_id("F0011"),
        AttemptNumber::FIRST,
        DeliveryNonce::generate(),
    );
    let command = wire::record_stored(
        &import,
        AttemptNumber::FIRST,
        &ClaimCheck::new(other, Sha256Digest::new([7; 32])),
        4,
        None,
        Utc::now(),
    );
    assert!(matches!(harness.client(BOARD).send(&command).await.unwrap(),
        CommandOutcome::Fault(status) if status.code == Code::PERMISSION_DENIED as i32));
    assert!(matches!(harness.client(WORKER).send(&command).await.unwrap(),
        CommandOutcome::Refused { code, .. } if code == "FOREIGN_STORAGE_REF"));
    assert!(matches!(
        status(&harness.lookup(&import).await),
        FileImportStatusKind::Pending(_)
    ));
}

#[tokio::test]
async fn a_worker_command_from_the_board_is_denied() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0010", Some(4)).await;
    let started = wire::start_attempt(
        &file_import_id,
        AttemptNumber::FIRST,
        DateTime::<Utc>::from(SystemTime::now()),
        DeliveryBudget::new(Duration::from_secs(580)).unwrap(),
    )
    .unwrap();

    let outcome = harness.client(BOARD).send(&started).await.unwrap();

    let CommandOutcome::Fault(denial) = outcome else {
        panic!("expected a denial, got {outcome:?}");
    };
    assert_eq!(denial.code, Code::PERMISSION_DENIED as i32, "{denial:?}");
    let response = harness.lookup(&file_import_id).await;
    let FileImportStatusKind::Pending(pending) = status(&response) else {
        panic!("expected pending, got {response:?}");
    };
    assert!(!pending.started);
}

#[tokio::test]
async fn a_transient_fetch_failure_naks_until_the_last_delivery_records_it() {
    let harness = Harness::start().await;
    let file_import_id = file_import_id("F0011");
    let fetcher = FakeFetcher::new();
    fetcher.answer(&file_import_id, Err(transient()));
    let worker = harness
        .worker_with(fetcher, harness.files.objects.clone(), WORKER)
        .await;
    harness.import("F0011", Some(4)).await;

    let early = harness
        .deliver(&worker, &file_import_id, harness.delivery(1).await)
        .await;
    let last = harness
        .deliver(&worker, &file_import_id, harness.delivery(LAST).await)
        .await;

    assert!(matches!(early, Disposition::Nak { .. }), "{early:?}");
    assert_eq!(
        last,
        Disposition::Ack(Handled::Failed(FetchFailureReason::ProviderUnavailable))
    );
    let record = harness
        .last_deliveries()
        .await
        .get(last_delivery::key(file_import_id.as_str(), 1))
        .await
        .unwrap()
        .expect("the last delivery is recorded");
    LastDelivery::decode(&record).unwrap();
}

#[tokio::test]
async fn an_early_delivery_leaves_no_last_delivery_record() {
    let harness = Harness::start().await;
    let file_import_id = file_import_id("F0012");
    let fetcher = FakeFetcher::new();
    fetcher.answer(&file_import_id, Err(transient()));
    let worker = harness
        .worker_with(fetcher, harness.files.objects.clone(), WORKER)
        .await;
    harness.import("F0012", Some(4)).await;

    harness
        .deliver(&worker, &file_import_id, harness.delivery(1).await)
        .await;

    let record = harness
        .last_deliveries()
        .await
        .get(last_delivery::key(file_import_id.as_str(), 1))
        .await
        .unwrap();
    assert!(record.is_none());
}

#[tokio::test]
async fn a_delivery_of_a_stored_attempt_is_acked_as_closed() {
    let harness = Harness::start().await;
    let file_import_id = file_import_id("F0013");
    let fetcher = FakeFetcher::new();
    fetcher.answer(&file_import_id, Ok(served(b"%PDF")));
    let worker = harness
        .worker_with(fetcher, harness.files.objects.clone(), WORKER)
        .await;
    harness.import("F0013", Some(4)).await;

    let first = harness
        .deliver(&worker, &file_import_id, harness.delivery(1).await)
        .await;
    let duplicate = harness
        .deliver(&worker, &file_import_id, harness.delivery(2).await)
        .await;

    assert!(matches!(first, Disposition::Ack(Handled::Stored(_))), "{first:?}");
    assert_eq!(duplicate, Disposition::Ack(Handled::AttemptClosed));
    assert_eq!(harness.object_names().await.len(), 1);
}

#[tokio::test]
async fn an_integrity_mismatch_naks_until_the_last_delivery_records_it() {
    let harness = Harness::start().await;
    let file_import_id = file_import_id("F0014");
    let fetcher = FakeFetcher::new();
    let mut lying = served(b"%PDF");
    lying.announced_size = Some(99);
    fetcher.answer(&file_import_id, Ok(lying));
    let worker = harness
        .worker_with(fetcher, harness.files.objects.clone(), WORKER)
        .await;
    harness.import("F0014", Some(4)).await;

    let early = harness
        .deliver(&worker, &file_import_id, harness.delivery(1).await)
        .await;
    let last = harness
        .deliver(&worker, &file_import_id, harness.delivery(LAST).await)
        .await;

    assert!(matches!(early, Disposition::Nak { .. }), "{early:?}");
    assert_eq!(
        last,
        Disposition::Ack(Handled::Failed(FetchFailureReason::IntegrityMismatch))
    );
    assert!(harness.object_names().await.is_empty());
}

#[tokio::test]
async fn a_failed_put_naks_until_the_last_delivery_records_storage_unavailable() {
    let harness = Harness::start().await;
    let file_import_id = file_import_id("F0015");
    let fetcher = FakeFetcher::new();
    fetcher.answer(&file_import_id, Ok(served(b"%PDF")));
    let js = harness.js();
    let gone = js
        .create_object_store(object_store::Config {
            bucket: "gone".to_owned(),
            ..Default::default()
        })
        .await
        .unwrap();
    js.delete_object_store("gone").await.unwrap();
    let worker = harness.worker_with(fetcher, gone, WORKER).await;
    harness.import("F0015", Some(4)).await;

    let early = harness
        .deliver(&worker, &file_import_id, harness.delivery(1).await)
        .await;
    let last = harness
        .deliver(&worker, &file_import_id, harness.delivery(LAST).await)
        .await;

    assert!(matches!(early, Disposition::Nak { .. }), "{early:?}");
    assert_eq!(
        last,
        Disposition::Ack(Handled::Failed(FetchFailureReason::StorageUnavailable))
    );
}

#[tokio::test]
async fn a_fetch_that_outlives_the_ack_wait_naks_until_the_last_delivery_records_it() {
    let harness = Harness::start().await;
    let file_import_id = file_import_id("F0016");
    let worker = harness
        .worker_with(HangingFetcher, harness.files.objects.clone(), WORKER)
        .await;
    harness.import("F0016", Some(4)).await;
    let consumer = harness.worker_incarnation().await;
    let short = |delivered| Delivery {
        consumer,
        delivered,
        consumer_seq: CONSUMER_SEQ,
        work_deadline: tokio::time::Instant::now() + Duration::from_millis(300),
    };

    let early = harness.deliver(&worker, &file_import_id, short(1)).await;
    let last = harness.deliver(&worker, &file_import_id, short(LAST)).await;

    assert!(matches!(early, Disposition::Nak { .. }), "{early:?}");
    assert_eq!(
        last,
        Disposition::Ack(Handled::Failed(FetchFailureReason::ProviderUnavailable))
    );
}

#[tokio::test]
async fn a_stored_outcome_after_another_one_is_acked_as_refused() {
    let harness = Harness::start().await;
    let file_import_id = file_import_id("F0017");
    let worker = harness
        .worker_with(
            ClosingFetcher(harness.client(WORKER)),
            harness.files.objects.clone(),
            WORKER,
        )
        .await;
    harness.import("F0017", Some(4)).await;

    let disposition = harness
        .deliver(&worker, &file_import_id, harness.delivery(1).await)
        .await;

    assert!(
        matches!(disposition, Disposition::Ack(Handled::Refused(_))),
        "{disposition:?}"
    );
    let response = harness.lookup(&file_import_id).await;
    let FileImportStatusKind::Failed(failed) = status(&response) else {
        panic!("expected failed, got {response:?}");
    };
    assert_eq!(failed.reason, FetchFailureReason::NotFound.to_proto());
}

fn advisory(stream_seq: u64) -> Vec<u8> {
    advisory_at(stream_seq, Utc::now())
}

fn advisory_at(stream_seq: u64, timestamp: DateTime<Utc>) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "type": "io.nats.jetstream.advisory.v1.max_deliver",
        "timestamp": timestamp,
        "stream": FILES_EVENTS_STREAM,
        "consumer": FILES_WORKER_CONSUMER,
        "stream_seq": stream_seq,
        "deliveries": LAST,
    }))
    .unwrap()
}

#[tokio::test]
async fn an_advisory_from_a_replaced_worker_consumer_is_stale() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0029", Some(4)).await;
    let opening = harness.opening(&file_import_id).await;
    let raised_before = advisory_at(opening.sequence, Utc::now() - chrono::Duration::seconds(1));
    harness
        .files
        .events
        .delete_consumer(FILES_WORKER_CONSUMER)
        .await
        .unwrap();
    topology::provision(&harness.js(), &harness.policy).await.unwrap();

    let outcome = harness
        .sweeper(SystemClock)
        .await
        .handle_advisory(&raised_before)
        .await
        .unwrap();

    assert_eq!(outcome, AdvisoryOutcome::Stale);
    let response = harness.lookup(&file_import_id).await;
    assert!(
        matches!(status(&response), FileImportStatusKind::Pending(_)),
        "{response:?}"
    );
}

#[tokio::test]
async fn the_backstop_reports_a_passed_attempt_with_no_last_delivery_record() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0030", Some(4)).await;
    harness.take_worker_delivery().await;
    let clock = MovableClock::now();
    let sweeper = harness.sweeper(clock.clone()).await;

    clock.advance(harness.policy.budget().as_duration() + Duration::from_secs(1));
    let report = sweeper.tick().await.unwrap();

    assert!(report.abandoned.is_empty(), "{report:?}");
    assert_eq!(report.unrecorded, vec![(file_import_id.as_str().to_owned(), 1)]);
}

#[tokio::test]
async fn closing_an_attempt_drops_its_last_delivery_record_without_a_row() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0031", Some(4)).await;
    let sweeper = harness.sweeper(SystemClock).await;
    sweeper.project().await.unwrap();
    let bucket = harness.last_deliveries().await;
    harness
        .last_delivery_record()
        .await
        .record(&bucket, &file_import_id, AttemptNumber::FIRST)
        .await
        .unwrap();
    sweep_bucket(&harness)
        .await
        .delete(open_row_key(&file_import_id))
        .await
        .unwrap();
    start(&harness, &file_import_id).await;
    close(&harness, &file_import_id).await;

    sweeper.project().await.unwrap();

    let record = bucket
        .get(last_delivery::key(file_import_id.as_str(), 1))
        .await
        .unwrap();
    assert!(record.is_none());
}

#[tokio::test]
async fn the_worker_drops_the_last_delivery_record_of_a_closed_attempt() {
    let harness = Harness::start().await;
    let file_import_id = file_import_id("F0032");
    let fetcher = FakeFetcher::new();
    fetcher.answer(&file_import_id, Ok(served(b"%PDF")));
    let worker = harness
        .worker_with(fetcher, harness.files.objects.clone(), WORKER)
        .await;
    harness.import("F0032", Some(4)).await;
    let first = harness
        .deliver(&worker, &file_import_id, harness.delivery(1).await)
        .await;

    let last = harness
        .deliver(&worker, &file_import_id, harness.delivery(LAST).await)
        .await;

    assert!(matches!(first, Disposition::Ack(Handled::Stored(_))), "{first:?}");
    assert_eq!(last, Disposition::Ack(Handled::AttemptClosed));
    let record = harness
        .last_deliveries()
        .await
        .get(last_delivery::key(file_import_id.as_str(), 1))
        .await
        .unwrap();
    assert!(record.is_none());
}

#[tokio::test]
async fn a_start_fold_rewrites_a_malformed_projection_row() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0033", Some(4)).await;
    let sweeper = harness.sweeper(SystemClock).await;
    sweeper.project().await.unwrap();
    sweep_bucket(&harness)
        .await
        .put(open_row_key(&file_import_id), Bytes::from_static(b"not a row"))
        .await
        .unwrap();
    start(&harness, &file_import_id).await;

    let projected = sweeper.project().await;

    assert!(projected.is_ok(), "{projected:?}");
    let rows = sweeper.open_attempts(&mut Default::default()).await.unwrap();
    let row = rows
        .iter()
        .find(|row| row.open.file_import_id == file_import_id.as_str())
        .expect("the attempt is projected");
    assert!(row.open.deadline.is_some(), "{row:?}");
}

async fn sweep_bucket(harness: &Harness) -> async_nats::jetstream::kv::Store {
    topology::open_sweeper(&harness.js(), &harness.files, &harness.policy, ConsumerDrift::Refuse)
        .await
        .unwrap()
        .sweep
}

fn open_row_key(file_import_id: &FileImportId) -> String {
    format!("{SWEEP_OPEN_KEY_PREFIX}.{file_import_id}.1")
}

async fn close(harness: &Harness, file_import_id: &FileImportId) {
    let failure = wire::record_failure(
        file_import_id,
        AttemptNumber::FIRST,
        recordable(FetchFailureReason::NotFound),
        None,
    );
    let outcome = harness.client(WORKER).send(&failure).await.unwrap();
    assert!(matches!(outcome, CommandOutcome::Accepted { .. }), "{outcome:?}");
}

#[tokio::test]
async fn an_advisory_abandons_an_unstarted_attempt() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0020", Some(4)).await;
    let opening = harness.opening(&file_import_id).await;

    let outcome = harness
        .sweeper(SystemClock)
        .await
        .handle_advisory(&advisory(opening.sequence))
        .await
        .unwrap();

    assert_eq!(
        outcome,
        AdvisoryOutcome::Abandoned(AbandonmentCause::DeliveriesExhausted)
    );
    let response = harness.lookup(&file_import_id).await;
    assert!(
        matches!(status(&response), FileImportStatusKind::Failed(_)),
        "{response:?}"
    );
}

#[tokio::test]
async fn an_advisory_for_a_stream_the_sweeper_cannot_fold_is_retried() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0039", Some(4)).await;
    let opening = harness.opening(&file_import_id).await;
    publish_undecodable(&harness, &file_import_id).await;

    let outcome = harness
        .sweeper(SystemClock)
        .await
        .handle_advisory(&advisory(opening.sequence))
        .await;

    assert!(
        matches!(outcome, Err(SweepError::Read(_))),
        "the advisory must be naked, not acked: {outcome:?}"
    );
}

#[tokio::test]
async fn an_advisory_defers_a_started_attempt_before_its_deadline() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0021", Some(4)).await;
    let opening = harness.opening(&file_import_id).await;
    start(&harness, &file_import_id).await;

    let outcome = harness
        .sweeper(SystemClock)
        .await
        .handle_advisory(&advisory(opening.sequence))
        .await
        .unwrap();

    assert_eq!(outcome, AdvisoryOutcome::Deferred);
}

#[tokio::test]
async fn the_backstop_abandons_a_last_delivery_no_worker_settled() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0022", Some(4)).await;
    harness.take_worker_delivery().await;
    let clock = MovableClock::now();
    harness
        .last_delivery_record()
        .await
        .record(&harness.last_deliveries().await, &file_import_id, AttemptNumber::FIRST)
        .await
        .unwrap();
    let sweeper = harness.sweeper(clock.clone()).await;

    let early = sweeper.tick().await.unwrap();
    clock.advance(harness.policy.ack_wait() + harness.policy.margin() + Duration::from_secs(1));
    let late = sweeper.tick().await.unwrap();

    assert!(early.abandoned.is_empty(), "{early:?}");
    assert_eq!(
        late.abandoned,
        vec![(
            file_import_id.as_str().to_owned(),
            1,
            AbandonmentCause::DeliveriesExhausted
        )]
    );
}

#[tokio::test]
async fn the_backstop_drops_a_record_older_than_the_consumer() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0023", Some(4)).await;
    let bucket = harness.last_deliveries().await;
    harness
        .last_delivery_record()
        .await
        .record(&bucket, &file_import_id, AttemptNumber::FIRST)
        .await
        .unwrap();
    let js = harness.js();
    harness
        .files
        .events
        .delete_consumer(FILES_WORKER_CONSUMER)
        .await
        .unwrap();
    topology::provision(&js, &harness.policy).await.unwrap();
    harness.take_worker_delivery().await;
    let clock = MovableClock::now();
    let sweeper = harness.sweeper(clock.clone()).await;

    clock.advance(harness.policy.ack_wait() + harness.policy.margin() + Duration::from_secs(1));
    let report = sweeper.tick().await.unwrap();

    assert!(report.abandoned.is_empty(), "{report:?}");
    let record = bucket
        .get(last_delivery::key(file_import_id.as_str(), 1))
        .await
        .unwrap();
    assert!(record.is_none());
}

#[tokio::test]
async fn the_backstop_keeps_but_does_not_act_on_a_record_written_under_a_lower_max_deliver() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0026", Some(4)).await;
    let bucket = harness.last_deliveries().await;
    harness
        .last_delivery_record()
        .await
        .record(&bucket, &file_import_id, AttemptNumber::FIRST)
        .await
        .unwrap();
    let (sweeper, clock, raised) = sweeper_after_raising_max_deliver(&harness).await;

    clock.advance(raised.ack_wait() + raised.margin() + Duration::from_secs(1));
    let report = sweeper.tick().await.unwrap();

    assert!(report.abandoned.is_empty(), "{report:?}");
    let record = bucket
        .get(last_delivery::key(file_import_id.as_str(), 1))
        .await
        .unwrap();
    assert!(record.is_some());
}

#[tokio::test]
async fn the_backstop_reports_an_attempt_recorded_under_a_lower_max_deliver_apart() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0040", Some(4)).await;
    let bucket = harness.last_deliveries().await;
    harness
        .last_delivery_record()
        .await
        .record(&bucket, &file_import_id, AttemptNumber::FIRST)
        .await
        .unwrap();
    let (sweeper, clock, raised) = sweeper_after_raising_max_deliver(&harness).await;

    clock.advance(raised.budget().as_duration() + Duration::from_secs(1));
    let report = sweeper.tick().await.unwrap();

    assert!(report.abandoned.is_empty(), "{report:?}");
    assert!(report.unrecorded.is_empty(), "{report:?}");
    assert_eq!(report.stale_limit, vec![(file_import_id.as_str().to_owned(), 1)]);
}

/// Raises the worker consumer's `max_deliver` in place, takes a worker
/// delivery, and opens a sweeper under the raised policy.
async fn sweeper_after_raising_max_deliver(
    harness: &Harness,
) -> (Sweeper<MovableClock>, MovableClock, RedeliveryPolicy) {
    let raised = RedeliveryPolicy::new(
        harness.policy.backoffs().to_vec(),
        MAX_DELIVER + 1,
        harness.policy.ack_wait(),
        harness.policy.margin(),
    )
    .unwrap();
    let js = harness.js();
    topology::provision(&js, &raised).await.unwrap();
    harness.take_worker_delivery().await;
    let opened = topology::open_sweeper(&js, &harness.files, &raised, ConsumerDrift::Refuse)
        .await
        .unwrap();
    let clock = MovableClock::now();
    let sweeper = Sweeper::new(
        harness.client(SWEEPER),
        harness.reader(),
        &opened,
        harness.files.objects.clone(),
        raised.clone(),
        clock.clone(),
    );
    (sweeper, clock, raised)
}

#[tokio::test]
async fn the_backstop_abandons_after_the_worker_records_its_last_delivery() {
    let harness = Harness::start().await;
    let file_import_id = file_import_id("F0027");
    // Under the board's principal every worker command is denied, so the
    // last delivery is recorded and naked with the attempt still unstarted.
    let worker = harness
        .worker_with(FakeFetcher::new(), harness.files.objects.clone(), BOARD)
        .await;
    harness.import("F0027", Some(4)).await;
    harness.take_worker_delivery().await;

    let last = harness
        .deliver(&worker, &file_import_id, harness.delivery(LAST).await)
        .await;
    let clock = MovableClock::now();
    let sweeper = harness.sweeper(clock.clone()).await;
    let early = sweeper.tick().await.unwrap();
    clock.advance(harness.policy.ack_wait() + harness.policy.margin() + Duration::from_secs(1));
    let late = sweeper.tick().await.unwrap();

    assert!(matches!(last, Disposition::Nak { .. }), "{last:?}");
    assert!(early.abandoned.is_empty(), "{early:?}");
    assert_eq!(
        late.abandoned,
        vec![(
            file_import_id.as_str().to_owned(),
            1,
            AbandonmentCause::DeliveriesExhausted
        )]
    );
}

#[tokio::test]
async fn a_lagging_sweeper_forgets_the_row_it_recreated_for_a_closed_attempt() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0028", Some(4)).await;
    let opening = harness.opening(&file_import_id).await;
    start(&harness, &file_import_id).await;
    let failure = wire::record_failure(
        &file_import_id,
        AttemptNumber::FIRST,
        recordable(FetchFailureReason::NotFound),
        None,
    );
    let outcome = harness.client(WORKER).send(&failure).await.unwrap();
    assert!(matches!(outcome, CommandOutcome::Accepted { .. }), "{outcome:?}");
    let clock = MovableClock::now();
    let sweeper = harness.sweeper(clock.clone()).await;
    sweeper.project().await.unwrap();

    assert!(sweeper.fold(opening.sequence).await.unwrap());
    let recreated = projected(&sweeper, &file_import_id).await;
    clock.advance(harness.policy.budget().as_duration() + Duration::from_secs(1));
    let report = sweeper.tick().await.unwrap();

    assert!(recreated, "the lagging fold recreates the row");
    assert!(report.queued_too_long.is_empty(), "{report:?}");
    assert!(!projected(&sweeper, &file_import_id).await);
}

async fn projected<C: EpochClock>(sweeper: &Sweeper<C>, file_import_id: &FileImportId) -> bool {
    sweeper
        .open_attempts(&mut Default::default())
        .await
        .unwrap()
        .iter()
        .any(|row| row.open.file_import_id == file_import_id.as_str())
}

#[tokio::test]
async fn a_delivery_whose_stream_this_version_cannot_fold_is_naked() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0029", Some(4)).await;
    publish_undecodable(&harness, &file_import_id).await;
    let worker = harness
        .worker_with(FakeFetcher::new(), harness.files.objects.clone(), WORKER)
        .await;

    let early = harness
        .deliver(&worker, &file_import_id, harness.delivery(1).await)
        .await;
    let last = harness
        .deliver(&worker, &file_import_id, harness.delivery(LAST).await)
        .await;

    assert!(matches!(early, Disposition::Nak { .. }), "{early:?}");
    assert!(matches!(last, Disposition::Nak { .. }), "{last:?}");
    let record = harness
        .last_deliveries()
        .await
        .get(last_delivery::key(file_import_id.as_str(), 1))
        .await
        .unwrap()
        .expect("the last delivery is recorded");
    LastDelivery::decode(&record).unwrap();
}

#[tokio::test]
async fn a_delivery_whose_import_fields_this_version_cannot_read_is_naked() {
    let harness = Harness::start().await;
    let source = harness.import("F0037", Some(4)).await;
    let file_import_id = file_import_id("F0038");
    publish_unreadable_request(&harness, &source, &file_import_id).await;
    let worker = harness
        .worker_with(FakeFetcher::new(), harness.files.objects.clone(), WORKER)
        .await;

    let disposition = harness
        .deliver(&worker, &file_import_id, harness.delivery(1).await)
        .await;

    assert!(matches!(disposition, Disposition::Nak { .. }), "{disposition:?}");
}

/// Opens `file_import_id` with a copy of the opening of `source` whose
/// declared file has no name, so replay rejects the opening event.
async fn publish_unreadable_request(harness: &Harness, source: &FileImportId, file_import_id: &FileImportId) {
    let opening = harness.opening(source).await;
    let mut requested = v1alpha1::FileImportRequested::decode_from_slice(&opening.payload).unwrap();
    let mut declared = requested.declared.as_option().unwrap().clone();
    declared.file_name = String::new();
    requested.declared = declared.into();
    requested.file_import_id = file_import_id.to_proto().into();
    let mut headers = opening.headers.clone();
    headers.insert(async_nats::header::NATS_MESSAGE_ID, Uuid::now_v7().to_string().as_str());
    let subject = FileImportSubjects::new().unwrap().subject(file_import_id).unwrap();
    harness
        .js()
        .publish_with_headers(subject.to_string(), headers, Bytes::from(requested.encode_to_vec()))
        .await
        .unwrap()
        .await
        .unwrap();
}

#[tokio::test]
async fn a_repeated_import_from_a_known_requester_keeps_the_newer_connection() {
    let harness = Harness::start().await;
    let first_requester = requester();
    let second_requester = RequesterRef::new("board:thread-2").unwrap();
    let (file_import_id, first) = harness
        .request_import_as("F0030", Some(4), &first_requester, &connection("connection-a"))
        .await;
    assert!(matches!(first, CommandOutcome::Accepted { .. }), "{first:?}");
    start(&harness, &file_import_id).await;
    let failure = wire::record_failure(
        &file_import_id,
        AttemptNumber::FIRST,
        recordable(FetchFailureReason::ConnectionUnavailable),
        None,
    );
    let outcome = harness.client(WORKER).send(&failure).await.unwrap();
    assert!(matches!(outcome, CommandOutcome::Accepted { .. }), "{outcome:?}");
    let (_, changed) = harness
        .request_import_as("F0030", Some(4), &second_requester, &connection("connection-b"))
        .await;
    let CommandOutcome::Accepted {
        stream_position: Some(position),
    } = changed
    else {
        panic!("expected the connection change to append, got {changed:?}");
    };

    let (_, repeated) = harness
        .request_import_as("F0030", Some(4), &first_requester, &connection("connection-a"))
        .await;

    let CommandOutcome::Accepted {
        stream_position: Some(unchanged),
    } = repeated
    else {
        panic!("expected the repeated import to be accepted, got {repeated:?}");
    };
    assert_eq!(unchanged, position);
    let loaded = harness.reader().load(&file_import_id).await.unwrap();
    assert_eq!(loaded.position, Some(position));
    assert_eq!(
        loaded.state.connection.as_option(),
        Some(&connection("connection-b").to_proto())
    );
}

#[tokio::test]
async fn the_sweeper_purges_at_once_the_chunks_of_a_deleted_object() {
    let harness = Harness::start().await;
    let objects = &harness.files.objects;
    objects.put("stray", &mut &b"stray"[..]).await.unwrap();
    let mut deleted = objects.info("stray").await.unwrap();
    deleted.deleted = true;
    // A deletion whose chunk purge failed: the tombstone is written and the
    // chunks are left behind.
    let js = harness.js();
    let object_stream = js.get_stream("OBJ_files").await.unwrap();
    let mut metadata = object_stream.info_with_subjects("$O.files.M.>").await.unwrap();
    let (subject, _) = metadata.next().await.expect("object metadata").unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("Nats-Rollup", "sub");
    js.publish_with_headers(subject, headers, serde_json::to_vec(&deleted).unwrap().into())
        .await
        .unwrap()
        .await
        .unwrap();

    let report = harness.sweeper(SystemClock).await.tick().await.unwrap();

    assert_eq!(report.purged_chunks, vec![deleted.nuid.clone()]);
    let mut chunks = object_stream
        .info_with_subjects(format!("$O.files.C.{}", deleted.nuid))
        .await
        .unwrap();
    assert!(chunks.next().await.is_none());
}

#[tokio::test]
async fn folding_an_opening_again_keeps_the_started_deadline() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0024", Some(4)).await;
    let opening = harness.opening(&file_import_id).await;
    start(&harness, &file_import_id).await;
    let sweeper = harness.sweeper(SystemClock).await;
    sweeper.project().await.unwrap();

    assert!(sweeper.fold(opening.sequence).await.unwrap());

    let rows = sweeper.open_attempts(&mut Default::default()).await.unwrap();
    let row = rows
        .iter()
        .find(|row| row.open.file_import_id == file_import_id.as_str())
        .expect("the attempt is projected");
    assert!(row.open.deadline.is_some(), "{row:?}");
}

#[tokio::test]
async fn the_sweeper_purges_chunks_no_object_names_after_a_budget() {
    let harness = Harness::start().await;
    let nuid = "STRAYCHUNKS0000000000A";
    let js = harness.js();
    js.publish(format!("$O.files.C.{nuid}"), Bytes::from_static(b"stray"))
        .await
        .unwrap()
        .await
        .unwrap();
    let clock = MovableClock::now();
    let sweeper = harness.sweeper(clock.clone()).await;

    let early = sweeper.tick().await.unwrap();
    clock.advance(harness.policy.budget().as_duration() + Duration::from_secs(1));
    let late = sweeper.tick().await.unwrap();

    assert!(early.purged_chunks.is_empty(), "{early:?}");
    assert_eq!(late.purged_chunks, vec![nuid.to_owned()]);
}

#[tokio::test]
async fn an_unreadable_import_does_not_fail_the_tick() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0025", Some(4)).await;
    publish_undecodable(&harness, &file_import_id).await;
    let stray = format!("imports/{}/1/{}", file_import_id.as_str(), Uuid::now_v7());
    harness
        .files
        .objects
        .put(stray.as_str(), &mut &b"stray"[..])
        .await
        .unwrap();

    let report = harness.sweeper(SystemClock).await.tick().await.unwrap();

    assert!(
        report.unreadable.contains(&file_import_id.as_str().to_owned()),
        "{report:?}"
    );
    assert!(report.retained_objects.contains(&stray), "{report:?}");
}

async fn start(harness: &Harness, file_import_id: &FileImportId) {
    let started = wire::start_attempt(
        file_import_id,
        AttemptNumber::FIRST,
        DateTime::<Utc>::from(SystemTime::now()),
        DeliveryBudget::new(Duration::from_secs(580)).unwrap(),
    )
    .unwrap();
    let outcome = harness.client(WORKER).send(&started).await.unwrap();
    assert!(matches!(outcome, CommandOutcome::Accepted { .. }), "{outcome:?}");
}

/// Appends an event the reader cannot decode to the import's stream.
async fn publish_undecodable(harness: &Harness, file_import_id: &FileImportId) {
    let subject = FileImportSubjects::new().unwrap().subject(file_import_id).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(trogon_decider_nats::TROGON_EVENT_TYPE, v1alpha1::FileStored::FULL_NAME);
    headers.insert(async_nats::header::NATS_MESSAGE_ID, Uuid::now_v7().to_string().as_str());
    harness
        .js()
        .publish_with_headers(subject.to_string(), headers, Bytes::from_static(b"\xff\xff\xff"))
        .await
        .unwrap()
        .await
        .unwrap();
}

#[tokio::test]
async fn an_advisory_raised_before_max_deliver_was_raised_still_abandons() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0035", Some(4)).await;
    let opening = harness.opening(&file_import_id).await;
    let exhausted = advisory(opening.sequence);
    let raised = RedeliveryPolicy::new(
        harness.policy.backoffs().to_vec(),
        MAX_DELIVER + 1,
        harness.policy.ack_wait(),
        harness.policy.margin(),
    )
    .unwrap();
    let js = harness.js();
    topology::provision(&js, &raised).await.unwrap();
    let opened = topology::open_sweeper(&js, &harness.files, &raised, ConsumerDrift::Refuse)
        .await
        .unwrap();
    let sweeper = Sweeper::new(
        harness.client(SWEEPER),
        harness.reader(),
        &opened,
        harness.files.objects.clone(),
        raised,
        SystemClock,
    );

    let outcome = sweeper.handle_advisory(&exhausted).await.unwrap();

    assert_eq!(
        outcome,
        AdvisoryOutcome::Abandoned(AbandonmentCause::DeliveriesExhausted)
    );
}

#[tokio::test]
async fn the_backstop_drops_a_record_naming_a_delivery_the_consumer_never_made() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0036", Some(4)).await;
    harness.take_worker_delivery().await;
    let bucket = harness.last_deliveries().await;
    LastDelivery {
        consumer: harness.worker_incarnation().await,
        delivered: LAST,
        consumer_seq: CONSUMER_SEQ + 1,
    }
    .record(&bucket, &file_import_id, AttemptNumber::FIRST)
    .await
    .unwrap();
    let clock = MovableClock::now();
    let sweeper = harness.sweeper(clock.clone()).await;

    clock.advance(harness.policy.ack_wait() + harness.policy.margin() + Duration::from_secs(1));
    let report = sweeper.tick().await.unwrap();

    assert!(report.abandoned.is_empty(), "{report:?}");
    let record = bucket
        .get(last_delivery::key(file_import_id.as_str(), 1))
        .await
        .unwrap();
    assert!(record.is_none());
}

#[tokio::test]
async fn the_backstop_drops_a_record_a_replaced_consumer_wrote_after_the_recreate() {
    let harness = Harness::start().await;
    let file_import_id = harness.import("F0041", Some(4)).await;
    let replaced = harness.worker_incarnation().await;
    let js = harness.js();
    harness
        .files
        .events
        .delete_consumer(FILES_WORKER_CONSUMER)
        .await
        .unwrap();
    topology::provision(&js, &harness.policy).await.unwrap();
    harness.take_worker_delivery().await;
    // A worker that outlived the recreate records its own last delivery under
    // a consumer sequence the new consumer has reached too.
    let bucket = harness.last_deliveries().await;
    LastDelivery {
        consumer: replaced,
        delivered: LAST,
        consumer_seq: CONSUMER_SEQ,
    }
    .record(&bucket, &file_import_id, AttemptNumber::FIRST)
    .await
    .unwrap();
    let clock = MovableClock::now();
    let sweeper = harness.sweeper(clock.clone()).await;

    clock.advance(harness.policy.ack_wait() + harness.policy.margin() + Duration::from_secs(1));
    let report = sweeper.tick().await.unwrap();

    assert!(report.abandoned.is_empty(), "{report:?}");
    let record = bucket
        .get(last_delivery::key(file_import_id.as_str(), 1))
        .await
        .unwrap();
    assert!(record.is_none());
}
