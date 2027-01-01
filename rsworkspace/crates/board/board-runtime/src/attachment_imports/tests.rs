//! Tests for the attachment import process manager.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use board_domain::board::{AccessContext, BoardAction, Grant, Grantee, Permission, Principal};
use board_domain::reactor::{ReactorEventCase, StepOutcome, v1 as reactor_v1};
use board_domain::thread::{Attachment, Content, Labels, ThreadAction, ThreadCommand, ThreadState};
use buffa::{MessageField, MessageName};
use buffa_types::google::protobuf::Any;
use trogon_decider::{EventEncode, EventType};
use trogon_decider_nats::JetStreamStore;
use trogon_decider_nats_server::{CommandEndpoint, SubjectPrefix, TenantPosition};
use trogon_decider_runtime::SnapshotCadence;
use trogon_files_domain::constants::FILES_ERROR_DOMAIN;
use trogon_files_domain::domain::{ConnectionResourceName, FileImportId, ProviderFileRef, RequesterRef, TenantAccount};
use trogon_files_domain::{FileImportAuthorizer, FilesPrincipals};
use trogon_files_service::host::FilesHost;
use trogon_files_service::reader::FileImportReader;
use trogon_files_service::redelivery::RedeliveryPolicy;
use trogon_files_service::serve::FilesServer;
use trogon_files_service::subjects::FileImportSubjects;
use trogon_files_service::topology;
use trogon_identity_types::PrincipalId;
use trogon_std::env::ReadEnv;
use trogonai_base_proto::google::rpc::{Code, ErrorInfo, Status};
use trogonai_board_threads_proto::threads::v1::__buffa::oneof::attachment::Source;
use trogonai_board_threads_proto::threads::v1::{
    AttachmentAvailability, ProviderSource, ThreadChange, ThreadEvent, TransferFenceDeclined,
    transfer_fence_declined::Reason,
};
use trogonai_files_proto::imports::v1alpha1::{
    __buffa::oneof::file_import_status::Kind as StatusKind, FileImportFailedStatus, FileImportPending,
    FileImportStatus, FileImportStoredStatus, GetFileImportRequest, GetFileImportResponse, ImportFile, RetryFileImport,
};
use trogonai_identity_proto::trogonai::files::types::v1alpha1::__buffa::oneof::provider_file_ref::Kind;
use trogonai_identity_proto::trogonai::files::types::v1alpha1::{
    ClaimCheck, DeclaredFile, FetchFailureReason, ProviderFileRef as ProtoProviderFileRef, SlackFileRef,
};
use uuid::Uuid;

use super::client::{
    ConnectionResolver, FileImportClient, FilesStatusError, NatsFileImportClient, is_terminal_failure,
};
use super::constants::{BOARD_TRIGGER_CONSUMER, EVENT_POLL, FILES_EVENT_SUBJECT_PREFIX, INDEX_BUCKET};
use super::index::{FloorWrite, IndexKey};
use super::{AttachmentImports, AttachmentSettle, is_decisive, provider_source};
use crate::Store;
use crate::access::Caller;
use crate::attachment_claims::AttachmentClaims;
use crate::reactors::{ProcessManager, ReactorKind};
use crate::test_support::Server;

const BOARD: &str = "brd_01jd0000000000000000000a01";
const OTHER_BOARD: &str = "brd_01jd0000000000000000000a02";
const THREAD: &str = "thr_01jd0000000000000000000b01";
const OTHER_THREAD: &str = "thr_01jd0000000000000000000b02";
macro_rules! attachment_fixture {
    ($number:literal) => {
        concat!("att_00000000-0000-4000-8000-00000000000", $number)
    };
}
const ATTACHMENT: &str = attachment_fixture!(1);
const OTHER_ATTACHMENT: &str = attachment_fixture!(2);

struct TestEnv(BTreeMap<String, String>);

impl ReadEnv for TestEnv {
    fn var(&self, key: &str) -> Result<String, std::env::VarError> {
        self.0.get(key).cloned().ok_or(std::env::VarError::NotPresent)
    }
}

fn caller() -> Caller {
    Caller {
        access: AccessContext {
            github: None,
            principal: Principal::Person("ada".to_owned().try_into().unwrap()),
            groups: Default::default(),
            role_cap: [
                Permission::Read,
                Permission::Post,
                Permission::Label,
                Permission::Manage,
            ]
            .into(),
            delegated_cap: None,
        },
        profile_details: None,
        credential_until: None,
        can_create_board: true,
        profile: Some("ops".into()),
    }
}

fn provider_attachment(id: &str, file_id: &str) -> Attachment {
    let slack = SlackFileRef {
        team_id: "T1".into(),
        file_id: file_id.into(),
        provider_revision: None,
    };
    Attachment {
        id: id.into(),
        name: "report.txt".into(),
        content_type: "text/plain".into(),
        size: 12,
        source: Some(Source::Provider(Box::new(ProviderSource {
            r#ref: ProtoProviderFileRef {
                kind: Some(Kind::SlackFile(Box::new(slack))),
            }
            .into(),
            location: Default::default(),
            connection: Default::default(),
            declared: DeclaredFile {
                file_name: "report.txt".into(),
                media_type: Some("text/plain".into()),
                declared_size: Some(12),
            }
            .into(),
            ..Default::default()
        }))),
        availability: Some(AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING.into()),
        ..Default::default()
    }
}

fn file_import_id(file_id: &str) -> FileImportId {
    let provider = ProviderFileRef::try_from(&ProtoProviderFileRef {
        kind: Some(Kind::SlackFile(Box::new(SlackFileRef {
            team_id: "T1".into(),
            file_id: file_id.into(),
            provider_revision: None,
        }))),
    })
    .unwrap();
    FileImportId::derive(&TenantAccount::new("tenant-a").unwrap(), &provider)
}

fn requester(board: &str, attachment: &str) -> String {
    format!("{board}.{attachment}")
}

fn stored_status() -> FileImportStatus {
    FileImportStatus {
        kind: Some(StatusKind::Stored(Box::new(FileImportStoredStatus {
            claim_check: MessageField::some(ClaimCheck::default()),
            size: 12,
            media_type: Some("text/plain".into()),
            stored_at: Default::default(),
        }))),
    }
}

fn failed_status(reason: FetchFailureReason) -> FileImportStatus {
    FileImportStatus {
        kind: Some(StatusKind::Failed(Box::new(FileImportFailedStatus {
            reason: reason.into(),
            retryable: true,
        }))),
    }
}

fn pending_status() -> FileImportStatus {
    FileImportStatus {
        kind: Some(StatusKind::Pending(Box::new(FileImportPending { started: true }))),
    }
}

fn response(file_import_id: &str, latest_attempt: u32, status: FileImportStatus) -> GetFileImportResponse {
    GetFileImportResponse {
        file_import_id: MessageField::some(
            trogonai_identity_proto::trogonai::files::types::v1alpha1::FileImportId {
                value: file_import_id.into(),
            },
        ),
        status: MessageField::some(status),
        latest_attempt,
    }
}

#[derive(Clone, Default)]
struct FakeFiles {
    state: Arc<Mutex<FakeState>>,
}

#[derive(Default)]
struct FakeState {
    imports: Vec<(Uuid, ImportFile)>,
    retries: Vec<(Uuid, RetryFileImport)>,
    import_attempts: Vec<(Uuid, ImportFile)>,
    retry_attempts: Vec<(Uuid, RetryFileImport)>,
    answers: BTreeMap<String, GetFileImportResponse>,
    sequence: VecDeque<Option<GetFileImportResponse>>,
    fail_imports: bool,
    import_refusals: BTreeMap<String, FakeFilesStatus>,
    retry_refusals: BTreeMap<String, FakeFilesStatus>,
    query_refusals: BTreeMap<String, FakeFilesStatus>,
    query_failures: BTreeSet<String>,
    queries: Vec<String>,
}

#[derive(Clone, Debug)]
struct FakeFilesStatus {
    code: Code,
    reason: &'static str,
    domain: &'static str,
}

impl FakeFilesStatus {
    fn files(code: Code, reason: &'static str) -> Self {
        Self {
            code,
            reason,
            domain: FILES_ERROR_DOMAIN,
        }
    }

    fn error(&self) -> anyhow::Error {
        let info = ErrorInfo {
            reason: self.reason.to_owned(),
            domain: self.domain.to_owned(),
            ..ErrorInfo::default()
        };
        FilesStatusError {
            subject: "files.service.board.FileImportService.GetFileImport".to_owned(),
            status: Status {
                code: self.code as i32,
                message: self.reason.to_owned(),
                details: vec![Any::pack(&info, ErrorInfo::TYPE_URL)],
            },
        }
        .into()
    }
}

impl FakeFiles {
    fn answer(&self, file_import_id: &str, requester: &str, answer: GetFileImportResponse) {
        self.state
            .lock()
            .unwrap()
            .answers
            .insert(format!("{file_import_id}|{requester}"), answer);
    }

    fn sequence(&self, answers: impl IntoIterator<Item = Option<GetFileImportResponse>>) {
        self.state.lock().unwrap().sequence.extend(answers);
    }

    fn imports(&self) -> Vec<(Uuid, ImportFile)> {
        self.state.lock().unwrap().imports.clone()
    }

    fn retries(&self) -> Vec<(Uuid, RetryFileImport)> {
        self.state.lock().unwrap().retries.clone()
    }

    fn import_attempts(&self) -> Vec<(Uuid, ImportFile)> {
        self.state.lock().unwrap().import_attempts.clone()
    }

    fn retry_attempts(&self) -> Vec<(Uuid, RetryFileImport)> {
        self.state.lock().unwrap().retry_attempts.clone()
    }

    fn queries(&self) -> Vec<String> {
        self.state.lock().unwrap().queries.clone()
    }

    fn refuse_import(&self, requester: &str, status: FakeFilesStatus) {
        self.state
            .lock()
            .unwrap()
            .import_refusals
            .insert(requester.to_owned(), status);
    }

    fn refuse_retry(&self, requester: &str, status: FakeFilesStatus) {
        self.state
            .lock()
            .unwrap()
            .retry_refusals
            .insert(requester.to_owned(), status);
    }

    fn refuse_query(&self, requester: &str, status: FakeFilesStatus) {
        self.state
            .lock()
            .unwrap()
            .query_refusals
            .insert(requester.to_owned(), status);
    }

    fn fail_query(&self, requester: &str) {
        self.state.lock().unwrap().query_failures.insert(requester.to_owned());
    }
}

#[async_trait]
impl FileImportClient for FakeFiles {
    async fn import_file(&self, command_id: Uuid, request: ImportFile) -> anyhow::Result<()> {
        let mut state = self.state.lock().unwrap();
        let requester = request
            .requester_ref
            .as_option()
            .map_or("", |requester| requester.value.as_str())
            .to_owned();
        state.import_attempts.push((command_id, request.clone()));
        if let Some(status) = state.import_refusals.get(&requester) {
            return Err(status.error());
        }
        if state.fail_imports {
            anyhow::bail!("import failed");
        }
        state.imports.push((command_id, request));
        Ok(())
    }

    async fn retry_file_import(&self, command_id: Uuid, request: RetryFileImport) -> anyhow::Result<()> {
        let mut state = self.state.lock().unwrap();
        let requester = request
            .requester_ref
            .as_option()
            .map_or("", |requester| requester.value.as_str())
            .to_owned();
        state.retry_attempts.push((command_id, request.clone()));
        if let Some(status) = state.retry_refusals.get(&requester) {
            return Err(status.error());
        }
        state.retries.push((command_id, request));
        Ok(())
    }

    async fn get_file_import(&self, request: GetFileImportRequest) -> anyhow::Result<Option<GetFileImportResponse>> {
        let mut state = self.state.lock().unwrap();
        let requester = request
            .requester_ref
            .as_option()
            .map_or("", |requester| requester.value.as_str())
            .to_owned();
        state.queries.push(requester.clone());
        if let Some(status) = state.query_refusals.get(&requester) {
            return Err(status.error());
        }
        if state.query_failures.remove(&requester) {
            anyhow::bail!("transient query failure");
        }
        if let Some(answer) = state.sequence.pop_front() {
            return Ok(answer);
        }
        let key = format!(
            "{}|{}",
            request.file_import_id.as_option().map_or("", |id| id.value.as_str()),
            request
                .requester_ref
                .as_option()
                .map_or("", |requester| requester.value.as_str())
        );
        Ok(state.answers.get(&key).cloned())
    }
}

struct FakeConnections;

#[async_trait]
impl ConnectionResolver for FakeConnections {
    async fn resolve(&self, _provider: &ProviderFileRef) -> anyhow::Result<ConnectionResourceName> {
        Ok(ConnectionResourceName::new("custody", "connection")?)
    }
}

async fn harness() -> (Server, Store, Caller, AttachmentImports, FakeFiles) {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await)
        .await
        .unwrap()
        .with_parent("tenant-a");
    let who = caller();
    for board in [BOARD, OTHER_BOARD] {
        store
            .mutate_board(board, &who, BoardAction::Create { name: "Files".into() })
            .await
            .unwrap();
    }
    let files = FakeFiles::default();
    let imports = AttachmentImports::open_with(
        &store,
        TenantAccount::new("tenant-a").unwrap(),
        Arc::new(files.clone()),
        Arc::new(FakeConnections),
    )
    .await
    .unwrap();
    (server, store, who, imports, files)
}

async fn add_attachment(store: &Store, who: &Caller, board: &str, thread: &str, attachment: &Attachment) {
    add_attachments(store, who, board, thread, vec![attachment.clone()]).await;
}

async fn add_attachments(store: &Store, who: &Caller, board: &str, thread: &str, attachments: Vec<Attachment>) {
    let command = ThreadCommand {
        can_write_locked: false,
        actor_is_workload: false,
        actor_profile: None,
        thread_id: thread.into(),
        actor: who.actor(),
        idempotency_key: Some(format!("test:{thread}")),
        action: ThreadAction::Post {
            channel: "dev".parse().unwrap(),
            content: Content {
                markdown: "a provider file".into(),
                blocks: Vec::new(),
                attachments,
            },
            labels: Labels::default(),
        },
    };
    store.append_thread(board, &command, None).await.unwrap();
}

fn attachment_of(state: &ThreadState, message: &str, attachment: &str) -> Attachment {
    state
        .message(message)
        .and_then(|message| message.content.as_option())
        .and_then(|content| content.attachments.iter().find(|saved| saved.id == attachment))
        .cloned()
        .unwrap()
}

fn availability(attachment: &Attachment) -> AttachmentAvailability {
    attachment
        .availability
        .as_ref()
        .and_then(|value| value.as_known())
        .unwrap()
}

async fn drain_triggers(imports: &AttachmentImports) {
    imports.drain_board_events(EVENT_POLL).await.unwrap();
    for board in [BOARD, OTHER_BOARD] {
        imports.gc_board(board).await.unwrap();
    }
}

fn wake_message(store: &Store, import_id: &str) -> async_nats::jetstream::Message {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(
        trogon_decider_nats::TROGON_EVENT_TYPE,
        trogonai_files_proto::imports::v1alpha1::FileStored::FULL_NAME,
    );
    async_nats::jetstream::Message {
        message: async_nats::Message {
            subject: async_nats::Subject::from(format!("{FILES_EVENT_SUBJECT_PREFIX}.{import_id}").as_str()),
            reply: None,
            payload: Default::default(),
            headers: Some(headers),
            status: None,
            description: None,
            length: 0,
        },
        context: store.tenant_store().js.clone(),
    }
}

#[test]
fn decisive_answer_table() {
    let stored = response("f", 3, stored_status());
    let failed = response(
        "f",
        3,
        failed_status(FetchFailureReason::FETCH_FAILURE_REASON_NOT_FOUND),
    );
    let pending = response("f", 3, pending_status());
    assert!(is_decisive(&stored, 0));
    assert!(is_decisive(&stored, 9));
    assert!(is_decisive(&failed, 2));
    assert!(!is_decisive(&failed, 3));
    assert!(!is_decisive(&failed, 4));
    assert!(!is_decisive(&pending, 0));
}

#[tokio::test]
async fn a_stale_step_never_lowers_a_floor() {
    let (_server, _store, _who, imports, _files) = harness().await;
    let key = IndexKey::new("import", BOARD, THREAD, ATTACHMENT);
    assert!(matches!(
        imports.index.write_floor(&key, 5).await.unwrap(),
        FloorWrite::Written
    ));
    assert!(matches!(
        imports.index.write_floor(&key, 3).await.unwrap(),
        FloorWrite::Unchanged
    ));
    assert_eq!(imports.index.get(&key).await.unwrap().unwrap().1.floor, 5);
    assert!(matches!(
        imports.index.write_floor(&key, 7).await.unwrap(),
        FloorWrite::Written
    ));
    assert_eq!(imports.index.get(&key).await.unwrap().unwrap().1.floor, 7);
}

#[tokio::test]
async fn a_stale_settle_uses_the_floor_already_in_the_index() {
    let (_server, store, who, imports, files) = harness().await;
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
    let import_id = file_import_id("F1").to_string();
    let key = IndexKey::new(&import_id, BOARD, THREAD, ATTACHMENT);
    imports.index.write_floor(&key, 5).await.unwrap();
    files.answer(
        &import_id,
        &requester(BOARD, ATTACHMENT),
        response(
            &import_id,
            4,
            failed_status(FetchFailureReason::FETCH_FAILURE_REASON_PROVIDER_UNAVAILABLE),
        ),
    );

    imports.settle_from_query(&key, 2).await.unwrap();

    assert_eq!(
        availability(&attachment_of(
            &store.thread_state(BOARD, THREAD).await.unwrap(),
            THREAD,
            ATTACHMENT
        )),
        AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING
    );
    assert_eq!(imports.index.get(&key).await.unwrap().unwrap().1.floor, 5);
}

#[tokio::test]
async fn concurrent_floor_writes_keep_the_highest_floor() {
    let (_server, _store, _who, imports, _files) = harness().await;
    let key = IndexKey::new("import", BOARD, THREAD, ATTACHMENT);
    let left = imports.index.clone();
    let right = imports.index.clone();
    let (first, second) = tokio::join!(async { left.write_floor(&key, 2).await.unwrap() }, async {
        right.write_floor(&key, 1).await.unwrap()
    },);
    assert!(matches!(first, FloorWrite::Written | FloorWrite::Unchanged));
    assert!(matches!(second, FloorWrite::Written | FloorWrite::Unchanged));
    assert_eq!(imports.index.get(&key).await.unwrap().unwrap().1.floor, 2);
}

#[tokio::test]
async fn concurrent_steps_issue_one_recorded_command() {
    let (_server, store, who, imports, files) = harness().await;
    let other = AttachmentImports::open_with(
        &store,
        TenantAccount::new("tenant-a").unwrap(),
        Arc::new(files.clone()),
        Arc::new(FakeConnections),
    )
    .await
    .unwrap();
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;

    let (first, second) = tokio::join!(
        imports.attachment_recorded(BOARD, THREAD, THREAD, &attachment),
        other.attachment_recorded(BOARD, THREAD, THREAD, &attachment)
    );
    first.unwrap();
    second.unwrap();

    let sent = files.imports();
    assert!(!sent.is_empty());
    assert!(sent.iter().all(|(command_id, _)| *command_id == sent[0].0));
    let events = ProcessManager::open(&store, ReactorKind::AttachmentImports)
        .await
        .unwrap()
        .events(BOARD)
        .await
        .unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(
                &event.event,
                Some(ReactorEventCase::Issued(issued)) if issued.step == file_import_id("F1").as_str()
            ))
            .count(),
        1
    );
}

#[tokio::test]
async fn one_import_settles_attachments_in_several_boards() {
    let (_server, store, who, imports, files) = harness().await;
    let first = provider_attachment(ATTACHMENT, "F1");
    let second = provider_attachment(OTHER_ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &first).await;
    add_attachment(&store, &who, OTHER_BOARD, OTHER_THREAD, &second).await;
    let import_id = file_import_id("F1").to_string();
    files.answer(
        &import_id,
        &requester(BOARD, ATTACHMENT),
        response(&import_id, 1, pending_status()),
    );
    files.answer(
        &import_id,
        &requester(OTHER_BOARD, OTHER_ATTACHMENT),
        response(&import_id, 1, pending_status()),
    );
    imports
        .attachment_recorded(BOARD, THREAD, THREAD, &first)
        .await
        .unwrap();
    imports
        .attachment_recorded(OTHER_BOARD, OTHER_THREAD, OTHER_THREAD, &second)
        .await
        .unwrap();
    let sent = files.imports();
    assert_eq!(sent.len(), 2);
    assert!(
        sent.iter()
            .all(|(_, request)| request.file_import_id.as_option().unwrap().value == import_id)
    );
    assert_eq!(
        sent.iter()
            .map(|(_, request)| request.requester_ref.as_option().unwrap().value.clone())
            .collect::<std::collections::BTreeSet<_>>(),
        [requester(BOARD, ATTACHMENT), requester(OTHER_BOARD, OTHER_ATTACHMENT)].into()
    );
    assert_eq!(imports.index.entries().await.unwrap().len(), 2);

    files.answer(
        &import_id,
        &requester(BOARD, ATTACHMENT),
        response(&import_id, 1, stored_status()),
    );
    files.answer(
        &import_id,
        &requester(OTHER_BOARD, OTHER_ATTACHMENT),
        response(&import_id, 1, stored_status()),
    );
    imports.reconcile().await.unwrap();
    assert_eq!(
        availability(&attachment_of(
            &store.thread_state(BOARD, THREAD).await.unwrap(),
            THREAD,
            ATTACHMENT
        )),
        AttachmentAvailability::ATTACHMENT_AVAILABILITY_AVAILABLE
    );
    assert_eq!(
        availability(&attachment_of(
            &store.thread_state(OTHER_BOARD, OTHER_THREAD).await.unwrap(),
            OTHER_THREAD,
            OTHER_ATTACHMENT
        )),
        AttachmentAvailability::ATTACHMENT_AVAILABILITY_AVAILABLE
    );
    assert!(imports.index.entries().await.unwrap().is_empty());
}

#[tokio::test]
async fn retry_uses_the_floor_the_query_chose_and_settles_above_it() {
    let (_server, store, who, imports, files) = harness().await;
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
    let import_id = file_import_id("F1").to_string();
    files.answer(
        &import_id,
        &requester(BOARD, ATTACHMENT),
        response(
            &import_id,
            2,
            failed_status(FetchFailureReason::FETCH_FAILURE_REASON_PROVIDER_UNAVAILABLE),
        ),
    );
    imports
        .attachment_recorded(BOARD, THREAD, THREAD, &attachment)
        .await
        .unwrap();
    let state = store.thread_state(BOARD, THREAD).await.unwrap();
    let saved = attachment_of(&state, THREAD, ATTACHMENT);
    assert_eq!(
        availability(&saved),
        AttachmentAvailability::ATTACHMENT_AVAILABILITY_UNAVAILABLE
    );
    assert_eq!(saved.settled_attempt, 2);
    assert_eq!(imports.index.entries().await.unwrap()[0].2.floor, 2);

    let retried = store
        .retry_attachment(BOARD, &who, THREAD, THREAD, ATTACHMENT)
        .await
        .unwrap();
    assert_eq!(retried.floor, 2);
    assert_eq!(
        availability(&attachment_of(
            &store.thread_state(BOARD, THREAD).await.unwrap(),
            THREAD,
            ATTACHMENT
        )),
        AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING
    );
    files.sequence([
        Some(response(
            &import_id,
            3,
            failed_status(FetchFailureReason::FETCH_FAILURE_REASON_PROVIDER_UNAVAILABLE),
        )),
        Some(response(
            &import_id,
            4,
            failed_status(FetchFailureReason::FETCH_FAILURE_REASON_PROVIDER_UNAVAILABLE),
        )),
    ]);
    let pending = attachment_of(&store.thread_state(BOARD, THREAD).await.unwrap(), THREAD, ATTACHMENT);
    imports.retry_requested(BOARD, THREAD, THREAD, &pending).await.unwrap();
    let retries = files.retries();
    assert_eq!(retries.len(), 1);
    assert_eq!(retries[0].1.failed_attempt, 3);
    let saved = attachment_of(&store.thread_state(BOARD, THREAD).await.unwrap(), THREAD, ATTACHMENT);
    assert_eq!(
        availability(&saved),
        AttachmentAvailability::ATTACHMENT_AVAILABILITY_UNAVAILABLE
    );
    assert_eq!(saved.settled_attempt, 4);
    assert_eq!(imports.index.entries().await.unwrap()[0].2.floor, 4);
}

#[tokio::test]
async fn a_retry_over_a_stored_or_pending_import_sends_no_retry_command() {
    for (status, latest) in [(stored_status(), 2), (pending_status(), 3)] {
        let (_server, store, who, imports, files) = harness().await;
        let attachment = provider_attachment(ATTACHMENT, "F1");
        add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
        let import_id = file_import_id("F1").to_string();
        files.answer(
            &import_id,
            &requester(BOARD, ATTACHMENT),
            response(
                &import_id,
                2,
                failed_status(FetchFailureReason::FETCH_FAILURE_REASON_PROVIDER_UNAVAILABLE),
            ),
        );
        imports
            .attachment_recorded(BOARD, THREAD, THREAD, &attachment)
            .await
            .unwrap();
        store
            .retry_attachment(BOARD, &who, THREAD, THREAD, ATTACHMENT)
            .await
            .unwrap();
        let pending = attachment_of(&store.thread_state(BOARD, THREAD).await.unwrap(), THREAD, ATTACHMENT);
        files.sequence([
            Some(response(&import_id, latest, status.clone())),
            Some(response(&import_id, latest, status)),
        ]);
        imports.retry_requested(BOARD, THREAD, THREAD, &pending).await.unwrap();
        assert!(files.retries().is_empty());
    }
}

#[tokio::test]
async fn reconcile_settles_an_entry_without_an_event_and_resumes_a_crashed_step() {
    let (_server, store, who, mut imports, files) = harness().await;
    imports.attempt_lease = std::time::Duration::ZERO;
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
    let import_id = file_import_id("F1").to_string();
    files.answer(
        &import_id,
        &requester(BOARD, ATTACHMENT),
        response(&import_id, 1, pending_status()),
    );
    imports
        .attachment_recorded(BOARD, THREAD, THREAD, &attachment)
        .await
        .unwrap();
    files.answer(
        &import_id,
        &requester(BOARD, ATTACHMENT),
        response(&import_id, 1, stored_status()),
    );
    imports.reconcile().await.unwrap();
    assert_eq!(
        availability(&attachment_of(
            &store.thread_state(BOARD, THREAD).await.unwrap(),
            THREAD,
            ATTACHMENT
        )),
        AttachmentAvailability::ATTACHMENT_AVAILABILITY_AVAILABLE
    );

    let attachment = provider_attachment(ATTACHMENT, "F2");
    let thread = "thr_01jd0000000000000000000b03";
    add_attachment(&store, &who, BOARD, thread, &attachment).await;
    let import_id = file_import_id("F2").to_string();
    files.state.lock().unwrap().fail_imports = true;
    let crashed = imports.attachment_recorded(BOARD, thread, thread, &attachment).await;
    assert!(crashed.is_err());
    files.state.lock().unwrap().fail_imports = false;
    files.answer(
        &import_id,
        &requester(BOARD, ATTACHMENT),
        response(&import_id, 1, stored_status()),
    );
    imports.reconcile().await.unwrap();
    assert_eq!(
        availability(&attachment_of(
            &store.thread_state(BOARD, thread).await.unwrap(),
            thread,
            ATTACHMENT
        )),
        AttachmentAvailability::ATTACHMENT_AVAILABILITY_AVAILABLE
    );
}

#[tokio::test]
async fn reconcile_leaves_a_pending_step_inside_its_lease_alone() {
    let (_server, store, who, imports, files) = harness().await;
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
    files.state.lock().unwrap().fail_imports = true;
    assert!(
        imports
            .attachment_recorded(BOARD, THREAD, THREAD, &attachment)
            .await
            .is_err()
    );
    files.state.lock().unwrap().fail_imports = false;
    let lane = imports.reactor.lane(BOARD, ATTACHMENT).await.unwrap();
    let pending = lane.pending.unwrap();

    let (key, _, entry) = imports.index.entries().await.unwrap().pop().unwrap();
    imports.reconcile_entry(&key, entry).await.unwrap();

    let lane = imports.reactor.lane(BOARD, ATTACHMENT).await.unwrap();
    assert_eq!(lane.pending.unwrap().attempt, pending.attempt);
    assert!(files.imports().is_empty());
}

#[tokio::test]
async fn reconcile_takes_over_an_expired_pending_step_with_a_new_attempt() {
    let (_server, store, who, mut imports, files) = harness().await;
    imports.attempt_lease = std::time::Duration::ZERO;
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
    files.state.lock().unwrap().fail_imports = true;
    assert!(
        imports
            .attachment_recorded(BOARD, THREAD, THREAD, &attachment)
            .await
            .is_err()
    );
    files.state.lock().unwrap().fail_imports = false;
    let pending = imports.reactor.lane(BOARD, ATTACHMENT).await.unwrap().pending.unwrap();
    let (key, _, entry) = imports.index.entries().await.unwrap().pop().unwrap();

    imports.reconcile_entry(&key, entry).await.unwrap();

    let events = ProcessManager::open(&store, ReactorKind::AttachmentImports)
        .await
        .unwrap()
        .events(BOARD)
        .await
        .unwrap();
    let attempts: Vec<_> = events
        .iter()
        .filter_map(|event| match &event.event {
            Some(ReactorEventCase::Issued(issued)) if issued.step == pending.step => Some(issued.attempt.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(attempts.len(), 2);
    assert_ne!(attempts[0], attempts[1]);
    assert_eq!(files.imports().len(), 1);
}

#[tokio::test]
async fn reconcile_deletes_an_entry_whose_attachment_is_gone() {
    let (_server, store, who, imports, _files) = harness().await;
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
    imports
        .attachment_recorded(BOARD, THREAD, THREAD, &attachment)
        .await
        .unwrap();
    let (key, _, entry) = imports.index.entries().await.unwrap().pop().unwrap();
    let command = ThreadCommand {
        can_write_locked: true,
        actor_is_workload: false,
        actor_profile: None,
        thread_id: THREAD.into(),
        actor: who.actor(),
        idempotency_key: None,
        action: ThreadAction::Delete {
            id: THREAD.into(),
            if_revision: None,
        },
    };
    store.thread(BOARD, &command).await.unwrap();
    assert_eq!(imports.index.entries().await.unwrap().len(), 1);

    imports.reconcile_entry(&key, entry).await.unwrap();

    assert!(imports.index.entries().await.unwrap().is_empty());
}

#[tokio::test]
async fn a_routed_board_store_keeps_the_tenant_identity() {
    let server = Server::start().await;
    let tenant = Store::open(server.jetstream().await)
        .await
        .unwrap()
        .with_parent("tenant-a");
    let routed = tenant
        .with_board_routes([(OTHER_BOARD.to_owned(), server.jetstream().await)])
        .unwrap();

    let scoped = routed.scoped_to_board(OTHER_BOARD).await.unwrap();

    assert_eq!(scoped.parent(), "tenant-a");
    assert_eq!(scoped.tenant_store().parent(), "tenant-a");
}

#[tokio::test]
async fn a_peer_routed_board_does_not_start_import_processing() {
    let server = Server::start().await;
    let tenant = Store::open(server.jetstream().await)
        .await
        .unwrap()
        .with_parent("tenant-a");
    let routed = tenant
        .with_board_routes([(OTHER_BOARD.to_owned(), server.jetstream().await)])
        .unwrap();
    let scoped = routed.scoped_to_board(OTHER_BOARD).await.unwrap();
    assert!(!scoped.is_tenant_local_board(OTHER_BOARD));
    let files = FakeFiles::default();
    let imports = AttachmentImports::open_with(
        &scoped,
        TenantAccount::new("tenant-a").unwrap(),
        Arc::new(files.clone()),
        Arc::new(FakeConnections),
    )
    .await
    .unwrap();
    let attachment = provider_attachment(ATTACHMENT, "F1");
    assert!(super::is_new_provider_attachment(&attachment));

    imports
        .attachment_recorded(OTHER_BOARD, OTHER_THREAD, OTHER_THREAD, &attachment)
        .await
        .unwrap();

    assert!(files.imports().is_empty());
    assert!(imports.index.entries().await.unwrap().is_empty());
    assert!(imports.reactor.lane(OTHER_BOARD, ATTACHMENT).await.unwrap().is_new());
}

#[tokio::test]
async fn imports_are_inert_until_files_is_configured() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    let env = TestEnv(BTreeMap::new());

    assert!(AttachmentImports::open(&store, &env).await.unwrap().is_none());

    assert!(store.js.get_stream("BOARD_REACTORS").await.is_err());
    assert!(
        store
            .js
            .get_stream(format!("KV_{}", super::constants::INDEX_BUCKET))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn settle_replies_distinguish_applied_already_held_stale_and_gone() {
    let (_server, store, who, _imports, _files) = harness().await;
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
    let import_id = file_import_id("F1").to_string();
    assert_eq!(
        store
            .link_attachment_file(
                AttachmentSettle {
                    board: BOARD,
                    thread: THREAD,
                    message: THREAD,
                    attachment: ATTACHMENT,
                    file_import_id: &import_id,
                    attempt: 1,
                },
                ClaimCheck::default(),
            )
            .await
            .unwrap(),
        board_domain::thread::AttachmentSettleOutcome::Applied
    );
    assert_eq!(
        store
            .link_attachment_file(
                AttachmentSettle {
                    board: BOARD,
                    thread: THREAD,
                    message: THREAD,
                    attachment: ATTACHMENT,
                    file_import_id: &import_id,
                    attempt: 1,
                },
                ClaimCheck::default(),
            )
            .await
            .unwrap(),
        board_domain::thread::AttachmentSettleOutcome::AlreadyHeld
    );
    assert_eq!(
        store
            .mark_attachment_unavailable(
                AttachmentSettle {
                    board: BOARD,
                    thread: THREAD,
                    message: THREAD,
                    attachment: ATTACHMENT,
                    file_import_id: &import_id,
                    attempt: 2,
                },
                FetchFailureReason::FETCH_FAILURE_REASON_NOT_FOUND,
                false,
            )
            .await
            .unwrap(),
        board_domain::thread::AttachmentSettleOutcome::IgnoredStale
    );
    assert_eq!(
        store
            .link_attachment_file(
                AttachmentSettle {
                    board: BOARD,
                    thread: THREAD,
                    message: THREAD,
                    attachment: ATTACHMENT,
                    file_import_id: &import_id,
                    attempt: 0,
                },
                ClaimCheck::default(),
            )
            .await
            .unwrap(),
        board_domain::thread::AttachmentSettleOutcome::IgnoredStale
    );
    assert_eq!(
        store
            .link_attachment_file(
                AttachmentSettle {
                    board: BOARD,
                    thread: THREAD,
                    message: "missing-message",
                    attachment: ATTACHMENT,
                    file_import_id: &import_id,
                    attempt: 3,
                },
                ClaimCheck::default(),
            )
            .await
            .unwrap(),
        board_domain::thread::AttachmentSettleOutcome::IgnoredGone
    );

    let other = provider_attachment(ATTACHMENT, "F2");
    add_attachment(&store, &who, BOARD, OTHER_THREAD, &other).await;
    let import_id = file_import_id("F2").to_string();
    assert_eq!(
        store
            .mark_attachment_unavailable(
                AttachmentSettle {
                    board: BOARD,
                    thread: OTHER_THREAD,
                    message: OTHER_THREAD,
                    attachment: ATTACHMENT,
                    file_import_id: &import_id,
                    attempt: 1,
                },
                FetchFailureReason::FETCH_FAILURE_REASON_NOT_FOUND,
                false,
            )
            .await
            .unwrap(),
        board_domain::thread::AttachmentSettleOutcome::Applied
    );
    assert_eq!(
        store
            .mark_attachment_unavailable(
                AttachmentSettle {
                    board: BOARD,
                    thread: OTHER_THREAD,
                    message: OTHER_THREAD,
                    attachment: ATTACHMENT,
                    file_import_id: &import_id,
                    attempt: 1,
                },
                FetchFailureReason::FETCH_FAILURE_REASON_NOT_FOUND,
                false,
            )
            .await
            .unwrap(),
        board_domain::thread::AttachmentSettleOutcome::AlreadyHeld
    );
    assert_eq!(
        store
            .mark_attachment_unavailable(
                AttachmentSettle {
                    board: BOARD,
                    thread: OTHER_THREAD,
                    message: OTHER_THREAD,
                    attachment: ATTACHMENT,
                    file_import_id: &import_id,
                    attempt: 0,
                },
                FetchFailureReason::FETCH_FAILURE_REASON_NOT_FOUND,
                false,
            )
            .await
            .unwrap(),
        board_domain::thread::AttachmentSettleOutcome::IgnoredStale
    );
}

#[tokio::test]
async fn index_deletes_use_the_revision_that_was_read() {
    let (_server, _store, _who, imports, _files) = harness().await;
    let key = IndexKey::new("import", BOARD, THREAD, ATTACHMENT);
    imports.index.write_floor(&key, 5).await.unwrap();
    let (revision, _) = imports.index.get(&key).await.unwrap().unwrap();
    imports.index.write_floor(&key, 9).await.unwrap();
    assert!(!imports.index.delete_at(&key, revision).await.unwrap());
    assert_eq!(imports.index.get(&key).await.unwrap().unwrap().1.floor, 9);

    imports
        .index
        .write_floor(&IndexKey::new("import", BOARD, THREAD, OTHER_ATTACHMENT), 1)
        .await
        .unwrap();
    imports
        .index
        .write_floor(&IndexKey::new("import", BOARD, OTHER_THREAD, ATTACHMENT), 1)
        .await
        .unwrap();
    imports
        .index
        .write_floor(&IndexKey::new("import", OTHER_BOARD, OTHER_THREAD, ATTACHMENT), 1)
        .await
        .unwrap();
    imports.gc_attachment(BOARD, THREAD, ATTACHMENT).await.unwrap();
    assert_eq!(imports.index.entries().await.unwrap().len(), 3);
    imports.gc_message(BOARD, THREAD).await.unwrap();
    assert_eq!(imports.index.entries().await.unwrap().len(), 2);
    imports.gc_board(BOARD).await.unwrap();
    assert_eq!(imports.index.entries().await.unwrap().len(), 1);
    assert_eq!(imports.index.entries().await.unwrap()[0].0.board, OTHER_BOARD);
}

#[tokio::test]
async fn a_files_outcome_event_wakes_the_process_manager_without_supplying_the_outcome() {
    let (_server, store, who, imports, files) = harness().await;
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
    let import_id = file_import_id("F1").to_string();
    files.answer(
        &import_id,
        &requester(BOARD, ATTACHMENT),
        response(&import_id, 1, pending_status()),
    );
    imports
        .attachment_recorded(BOARD, THREAD, THREAD, &attachment)
        .await
        .unwrap();
    let _stream = store
        .js
        .create_stream(async_nats::jetstream::stream::Config {
            name: super::constants::FILES_EVENT_STREAM.into(),
            subjects: vec![format!("{}.>", super::constants::FILES_EVENT_SUBJECT_PREFIX)],
            ..Default::default()
        })
        .await
        .unwrap();
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(
        trogon_decider_nats::TROGON_EVENT_TYPE,
        trogonai_files_proto::imports::v1alpha1::FileStored::FULL_NAME,
    );
    store
        .js
        .publish_with_headers(
            format!("{}.{import_id}", super::constants::FILES_EVENT_SUBJECT_PREFIX),
            headers,
            Vec::new().into(),
        )
        .await
        .unwrap()
        .await
        .unwrap();
    files.answer(
        &import_id,
        &requester(BOARD, ATTACHMENT),
        response(&import_id, 1, stored_status()),
    );
    imports.wake(EVENT_POLL).await.unwrap();
    assert_eq!(
        availability(&attachment_of(
            &store.thread_state(BOARD, THREAD).await.unwrap(),
            THREAD,
            ATTACHMENT
        )),
        AttachmentAvailability::ATTACHMENT_AVAILABILITY_AVAILABLE
    );
}

#[tokio::test]
async fn provider_attachment_authorization_never_opens_the_blob_bucket() {
    let (_server, store, who, _imports, _files) = harness().await;
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
    let claims = AttachmentClaims {
        ids: vec![ATTACHMENT.to_owned()],
        same_channel_only: false,
    };
    let attachments = store
        .attachments_for_message(BOARD, &who, &"dev".parse().unwrap(), &claims)
        .await
        .unwrap();
    assert_eq!(attachments[0].id, ATTACHMENT);
    assert!(
        store
            .js
            .get_object_store(crate::attachments::constants::BLOB_BUCKET)
            .await
            .is_err(),
        "provider authorization must not create or read the direct-upload bucket"
    );

    let uploaded = store
        .upload_attachment(BOARD, &who, Some("direct.txt"), Some("text/plain"), b"abc")
        .await
        .unwrap();
    assert!(uploaded.uploader.is_set());
}

#[tokio::test]
async fn a_new_provider_attachment_records_its_step_on_the_attachment_import_stream() {
    let (_server, store, who, imports, _files) = harness().await;
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
    imports
        .attachment_recorded(BOARD, THREAD, THREAD, &attachment)
        .await
        .unwrap();
    let events = ProcessManager::open(&store, ReactorKind::AttachmentImports)
        .await
        .unwrap()
        .events(BOARD)
        .await
        .unwrap();
    let issued = events
        .iter()
        .find_map(|event| match &event.event {
            Some(ReactorEventCase::Issued(issued)) => Some(issued),
            _ => None,
        })
        .unwrap();
    assert_eq!(issued.lane, ATTACHMENT);
    assert_eq!(issued.step, file_import_id("F1").as_str());
    assert_eq!(
        issued.command.as_known(),
        Some(reactor_v1::ReactorCommand::REACTOR_COMMAND_IMPORT_ATTACHMENT)
    );
}

#[tokio::test]
async fn retry_attachment_is_only_accepted_from_unavailable() {
    let (_server, store, who, _imports, _files) = harness().await;
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
    let error = store
        .retry_attachment(BOARD, &who, THREAD, THREAD, ATTACHMENT)
        .await
        .unwrap_err();
    assert!(error.chain().any(|cause| matches!(
        cause.downcast_ref(),
        Some(board_domain::thread::ThreadError::AttachmentNotRetryable)
    )));
}

#[tokio::test]
async fn retry_attachment_requires_read_on_the_target_channel() {
    let (_server, store, who, _imports, _files) = harness().await;
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
    let mut reader = caller();
    reader.access.principal = Principal::Person("reader".to_owned().try_into().unwrap());
    store
        .mutate_board(
            BOARD,
            &who,
            BoardAction::Grant(Grant {
                id: "reader-other".into(),
                grantee: Grantee::Individual(reader.access.principal.clone()),
                pattern: board_domain::board::ChannelPattern::Exact("other".parse().unwrap()),
                permissions: BTreeSet::from([Permission::Read]),
            }),
        )
        .await
        .unwrap();

    let error = store
        .retry_attachment(BOARD, &reader, THREAD, THREAD, ATTACHMENT)
        .await
        .unwrap_err();

    assert!(
        error
            .chain()
            .any(|cause| matches!(cause.downcast_ref(), Some(crate::access::AccessError::Denied)))
    );
}

#[tokio::test]
async fn a_user_command_cannot_create_a_provider_source() {
    let (_server, store, who, _imports, _files) = harness().await;
    let command = ThreadCommand {
        can_write_locked: false,
        actor_is_workload: false,
        actor_profile: None,
        thread_id: THREAD.into(),
        actor: who.actor(),
        idempotency_key: None,
        action: ThreadAction::Post {
            channel: "dev".parse().unwrap(),
            content: Content {
                markdown: "provider file".into(),
                blocks: Vec::new(),
                attachments: vec![provider_attachment(ATTACHMENT, "F1")],
            },
            labels: Labels::default(),
        },
    };
    let error = store.thread(BOARD, &command).await.unwrap_err();
    assert!(
        error
            .chain()
            .any(|cause| matches!(cause.downcast_ref(), Some(crate::access::AccessError::Denied)))
    );
}

#[tokio::test]
async fn board_commands_and_queries_interoperate_with_the_files_host() {
    let server = Server::start().await;
    let js = server.jetstream().await;
    let policy = RedeliveryPolicy::v1().unwrap();
    let files = topology::provision(&js, &policy).await.unwrap();
    let subjects = FileImportSubjects::new().unwrap();
    let endpoint = CommandEndpoint::new(
        SubjectPrefix::new(trogon_files_service::constants::FILES_SUBJECT_PREFIX).unwrap(),
        TenantPosition::Absent,
    )
    .unwrap();
    let query_endpoint = FilesHost::query_endpoint_for(&endpoint).unwrap();
    let host = FilesHost::new(
        endpoint,
        query_endpoint,
        JetStreamStore::builder(js.clone(), files.events.clone(), files.snapshots.clone())
            .with_subject_resolver(subjects.clone()),
        FileImportReader::new(files.events.clone(), subjects),
        FileImportAuthorizer::new(FilesPrincipals {
            board: PrincipalId::new("board").unwrap(),
            worker: PrincipalId::new("files-worker").unwrap(),
            sweeper: PrincipalId::new("files-sweeper").unwrap(),
        }),
        TenantAccount::new("tenant-a").unwrap(),
        SnapshotCadence::every_events(32),
    );
    let files_server = FilesServer::bind(js.client().clone(), host).await.unwrap();
    tokio::spawn(files_server.run(std::future::pending::<()>()));

    let store = Store::open(js.clone()).await.unwrap().with_parent("tenant-a");
    let who = caller();
    store
        .mutate_board(BOARD, &who, BoardAction::Create { name: "Files".into() })
        .await
        .unwrap();
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
    let env = TestEnv(BTreeMap::from([
        (super::constants::FILES_PRINCIPAL_ENV.to_owned(), "board".to_owned()),
        (
            super::constants::CONNECTION_PROJECT_ENV.to_owned(),
            "custody".to_owned(),
        ),
        (super::constants::CONNECTION_ID_ENV.to_owned(), "connection".to_owned()),
    ]));
    let imports = AttachmentImports::open(&store, &env).await.unwrap().unwrap();

    imports
        .attachment_recorded(BOARD, THREAD, THREAD, &attachment)
        .await
        .unwrap();

    let import_id = file_import_id("F1");
    let request = GetFileImportRequest {
        file_import_id: MessageField::some(import_id.to_proto()),
        requester_ref: MessageField::some(RequesterRef::new(requester(BOARD, ATTACHMENT)).unwrap().to_proto()),
    };
    let client = NatsFileImportClient::new(js.client().clone(), "files", "board");
    let answer = client.get_file_import(request.clone()).await.unwrap().unwrap();
    assert_eq!(answer.latest_attempt, 1);
    assert!(matches!(
        answer.status.as_option().and_then(|status| status.kind.as_ref()),
        Some(StatusKind::Pending(_))
    ));

    let mut other_requester = request.clone();
    other_requester.requester_ref = MessageField::some(
        RequesterRef::new(requester(BOARD, OTHER_ATTACHMENT))
            .unwrap()
            .to_proto(),
    );
    assert!(client.get_file_import(other_requester).await.unwrap().is_none());

    let intruder = NatsFileImportClient::new(js.client().clone(), "files", "intruder");
    let error = intruder.get_file_import(request).await.unwrap_err();
    let status = error.downcast_ref::<FilesStatusError>().unwrap();
    assert_eq!(
        status.status.code,
        trogonai_base_proto::google::rpc::Code::PermissionDenied as i32
    );
    assert_eq!(status.error_info().unwrap().reason, "PRINCIPAL_UNAUTHORIZED");

    let source = provider_source(&attachment).unwrap();
    let provider_ref = ProviderFileRef::try_from(source.r#ref.as_option().unwrap()).unwrap();
    let import = ImportFile {
        file_import_id: MessageField::some(
            FileImportId::derive(&TenantAccount::new("tenant-a").unwrap(), &provider_ref).to_proto(),
        ),
        provider_ref: MessageField::some(source.r#ref.as_option().cloned().unwrap_or_default()),
        location_hint: source.location.clone(),
        declared: MessageField::some(source.declared.as_option().cloned().unwrap_or_default()),
        connection: MessageField::some(ConnectionResourceName::new("custody", "connection").unwrap().to_proto()),
        requester_ref: MessageField::some(RequesterRef::new(requester(BOARD, ATTACHMENT)).unwrap().to_proto()),
    };
    let error = intruder.import_file(Uuid::new_v4(), import).await.unwrap_err();
    let status = error.downcast_ref::<FilesStatusError>().unwrap();
    assert_eq!(
        status.status.code,
        trogonai_base_proto::google::rpc::Code::PermissionDenied as i32
    );
    assert_eq!(status.error_info().unwrap().reason, "PRINCIPAL_UNAUTHORIZED");
}

#[tokio::test]
async fn trigger_replay_acknowledges_a_declined_transfer_fence() {
    let (_server, store, who, imports, files) = harness().await;
    let fence = ThreadEvent {
        change: ThreadChange {
            change: Some(
                TransferFenceDeclined {
                    transfer_id: "a".repeat(64),
                    reason: Reason::Enrolled,
                }
                .into(),
            ),
        }
        .into(),
        ..Default::default()
    };
    let stream = store.tenant_store().stream();
    let head = stream.get_info().await.unwrap().state.last_sequence;
    assert!(
        store
            .seed_fixture_event(
                head,
                format!("trogonai.board.v1.events.{BOARD}.thread.{OTHER_THREAD}"),
                fence.event_type().unwrap(),
                &who.actor(),
                fence.encode().unwrap(),
            )
            .await
            .unwrap()
    );
    add_attachment(&store, &who, BOARD, THREAD, &provider_attachment(ATTACHMENT, "F1")).await;

    drain_triggers(&imports).await;

    assert_eq!(files.imports().len(), 1);
    let consumer = stream
        .get_consumer::<async_nats::jetstream::consumer::pull::Config>(BOARD_TRIGGER_CONSUMER)
        .await
        .unwrap();
    let acknowledged = tokio::time::timeout(Duration::from_secs(2), async {
        while consumer.get_info().await.unwrap().num_ack_pending != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(
        acknowledged.is_ok(),
        "thread trigger deliveries remained unacknowledged"
    );
}

#[tokio::test]
async fn reconcile_continues_after_a_malformed_index_entry() {
    let (_server, store, who, imports, files) = harness().await;
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
    drain_triggers(&imports).await;
    let import_id = file_import_id("F1").to_string();
    let key = IndexKey::new(&import_id, BOARD, THREAD, ATTACHMENT);
    imports.index.write_floor(&key, 0).await.unwrap();
    files.answer(
        &import_id,
        &requester(BOARD, ATTACHMENT),
        response(&import_id, 1, stored_status()),
    );
    let bucket = store.tenant_store().js.get_key_value(INDEX_BUCKET).await.unwrap();
    bucket
        .put(format!("a-import.{BOARD}.{THREAD}.{ATTACHMENT}"), "not-json".into())
        .await
        .unwrap();

    let error = imports.reconcile().await.unwrap_err();

    assert!(format!("{error:#}").contains("a-import"));
    assert_eq!(
        availability(&attachment_of(
            &store.thread_state(BOARD, THREAD).await.unwrap(),
            THREAD,
            ATTACHMENT
        )),
        AttachmentAvailability::ATTACHMENT_AVAILABILITY_AVAILABLE
    );
}

#[tokio::test]
async fn reconcile_continues_after_a_transient_entry_failure() {
    let (_server, store, who, imports, files) = harness().await;
    let first = provider_attachment(ATTACHMENT, "F1");
    let second = provider_attachment(OTHER_ATTACHMENT, "F2");
    add_attachments(&store, &who, BOARD, THREAD, vec![first, second]).await;
    drain_triggers(&imports).await;
    let failing_import = file_import_id("F1").to_string();
    let good_import = file_import_id("F2").to_string();
    let failing_key = IndexKey::new(&failing_import, BOARD, THREAD, ATTACHMENT);
    let good_key = IndexKey::new(&good_import, BOARD, THREAD, OTHER_ATTACHMENT);
    imports.index.write_floor(&failing_key, 0).await.unwrap();
    imports.index.write_floor(&good_key, 0).await.unwrap();
    files.fail_query(&requester(BOARD, ATTACHMENT));
    files.answer(
        &good_import,
        &requester(BOARD, OTHER_ATTACHMENT),
        response(&good_import, 1, stored_status()),
    );

    let error = imports.reconcile().await.unwrap_err();

    assert!(format!("{error:#}").contains(&failing_import));
    let state = store.thread_state(BOARD, THREAD).await.unwrap();
    assert_eq!(
        availability(&attachment_of(&state, THREAD, ATTACHMENT)),
        AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING
    );
    assert_eq!(
        availability(&attachment_of(&state, THREAD, OTHER_ATTACHMENT)),
        AttachmentAvailability::ATTACHMENT_AVAILABILITY_AVAILABLE
    );
    let queries = files.queries();
    assert!(queries.contains(&requester(BOARD, ATTACHMENT)));
    assert!(queries.contains(&requester(BOARD, OTHER_ATTACHMENT)));
}

#[tokio::test]
async fn a_wake_continues_after_a_malformed_index_entry_and_requests_redelivery() {
    let (_server, store, who, imports, files) = harness().await;
    let first = provider_attachment(ATTACHMENT, "F1");
    let second = provider_attachment(OTHER_ATTACHMENT, "F1");
    add_attachments(&store, &who, BOARD, THREAD, vec![first, second]).await;
    drain_triggers(&imports).await;
    let import_id = file_import_id("F1").to_string();
    let good_key = IndexKey::new(&import_id, BOARD, THREAD, OTHER_ATTACHMENT);
    imports.index.write_floor(&good_key, 0).await.unwrap();
    files.answer(
        &import_id,
        &requester(BOARD, OTHER_ATTACHMENT),
        response(&import_id, 1, stored_status()),
    );
    let bucket = store.tenant_store().js.get_key_value(INDEX_BUCKET).await.unwrap();
    bucket
        .put(format!("{import_id}.{BOARD}.{THREAD}.{ATTACHMENT}"), "not-json".into())
        .await
        .unwrap();

    let result = imports.wake_message(&wake_message(&store, &import_id)).await;

    assert!(result.is_err());
    assert_eq!(
        availability(&attachment_of(
            &store.thread_state(BOARD, THREAD).await.unwrap(),
            THREAD,
            OTHER_ATTACHMENT
        )),
        AttachmentAvailability::ATTACHMENT_AVAILABILITY_AVAILABLE
    );
}

#[tokio::test]
async fn a_wake_continues_after_a_transient_entry_failure_and_requests_redelivery() {
    let (_server, store, who, imports, files) = harness().await;
    let first = provider_attachment(ATTACHMENT, "F1");
    let second = provider_attachment(OTHER_ATTACHMENT, "F1");
    add_attachments(&store, &who, BOARD, THREAD, vec![first, second]).await;
    drain_triggers(&imports).await;
    let import_id = file_import_id("F1").to_string();
    let failing_key = IndexKey::new(&import_id, BOARD, THREAD, ATTACHMENT);
    let good_key = IndexKey::new(&import_id, BOARD, THREAD, OTHER_ATTACHMENT);
    imports.index.write_floor(&failing_key, 0).await.unwrap();
    imports.index.write_floor(&good_key, 0).await.unwrap();
    files.fail_query(&requester(BOARD, ATTACHMENT));
    files.answer(
        &import_id,
        &requester(BOARD, OTHER_ATTACHMENT),
        response(&import_id, 1, stored_status()),
    );

    let result = imports.wake_message(&wake_message(&store, &import_id)).await;

    assert!(result.is_err());
    assert_eq!(
        availability(&attachment_of(
            &store.thread_state(BOARD, THREAD).await.unwrap(),
            THREAD,
            OTHER_ATTACHMENT
        )),
        AttachmentAvailability::ATTACHMENT_AVAILABILITY_AVAILABLE
    );
    let queries = files.queries();
    assert!(queries.contains(&requester(BOARD, ATTACHMENT)));
    assert!(queries.contains(&requester(BOARD, OTHER_ATTACHMENT)));
}

#[tokio::test]
async fn a_terminal_import_refusal_dead_letters_the_step_without_a_files_outcome() {
    let (_server, store, who, imports, files) = harness().await;
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
    files.refuse_import(
        &requester(BOARD, ATTACHMENT),
        FakeFilesStatus::files(Code::FailedPrecondition, "PROVIDER_REF_MISMATCH"),
    );

    imports
        .attachment_recorded(BOARD, THREAD, THREAD, &attachment)
        .await
        .unwrap();

    let lane = imports.reactor.lane(BOARD, ATTACHMENT).await.unwrap();
    assert!(lane.pending.is_none());
    assert_eq!(lane.outcome, Some(StepOutcome::DeadLettered));
    assert_eq!(files.import_attempts().len(), 1);
    assert!(files.imports().is_empty());
    assert_eq!(
        availability(&attachment_of(
            &store.thread_state(BOARD, THREAD).await.unwrap(),
            THREAD,
            ATTACHMENT
        )),
        AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING
    );

    imports
        .attachment_recorded(BOARD, THREAD, THREAD, &attachment)
        .await
        .unwrap();
    assert_eq!(files.import_attempts().len(), 1);

    imports.reconcile().await.unwrap();
    assert_eq!(files.import_attempts().len(), 1);
    assert_eq!(
        imports.reactor.lane(BOARD, ATTACHMENT).await.unwrap().outcome,
        Some(StepOutcome::DeadLettered)
    );
}

#[tokio::test]
async fn a_terminal_retry_refusal_settles_the_real_failure_and_stops_redelivery() {
    let (_server, store, who, imports, files) = harness().await;
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
    let import_id = file_import_id("F1").to_string();
    files.answer(
        &import_id,
        &requester(BOARD, ATTACHMENT),
        response(
            &import_id,
            1,
            failed_status(FetchFailureReason::FETCH_FAILURE_REASON_PROVIDER_UNAVAILABLE),
        ),
    );
    imports
        .attachment_recorded(BOARD, THREAD, THREAD, &attachment)
        .await
        .unwrap();
    store
        .retry_attachment(BOARD, &who, THREAD, THREAD, ATTACHMENT)
        .await
        .unwrap();
    let pending = attachment_of(&store.thread_state(BOARD, THREAD).await.unwrap(), THREAD, ATTACHMENT);
    files.answer(
        &import_id,
        &requester(BOARD, ATTACHMENT),
        response(
            &import_id,
            2,
            failed_status(FetchFailureReason::FETCH_FAILURE_REASON_PROVIDER_UNAVAILABLE),
        ),
    );
    files.refuse_retry(
        &requester(BOARD, ATTACHMENT),
        FakeFilesStatus::files(Code::FailedPrecondition, "ATTEMPTS_EXHAUSTED"),
    );

    imports.retry_requested(BOARD, THREAD, THREAD, &pending).await.unwrap();

    let lane = imports.reactor.lane(BOARD, ATTACHMENT).await.unwrap();
    assert!(lane.pending.is_none());
    assert_eq!(lane.outcome, Some(StepOutcome::DeadLettered));
    assert!(files.retries().is_empty());
    assert_eq!(files.retry_attempts().len(), 1);
    let saved = attachment_of(&store.thread_state(BOARD, THREAD).await.unwrap(), THREAD, ATTACHMENT);
    assert_eq!(
        availability(&saved),
        AttachmentAvailability::ATTACHMENT_AVAILABILITY_UNAVAILABLE
    );
    assert_eq!(saved.settled_attempt, 2);
    assert_eq!(imports.index.entries().await.unwrap()[0].2.floor, 2);

    imports.reconcile().await.unwrap();
    assert_eq!(files.retry_attempts().len(), 1);
}

#[tokio::test]
async fn a_terminal_query_refusal_is_acknowledged_without_a_board_outcome() {
    let (_server, store, who, imports, files) = harness().await;
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
    drain_triggers(&imports).await;
    let import_id = file_import_id("F1").to_string();
    let key = IndexKey::new(&import_id, BOARD, THREAD, ATTACHMENT);
    imports.index.write_floor(&key, 0).await.unwrap();
    files.refuse_query(
        &requester(BOARD, ATTACHMENT),
        FakeFilesStatus::files(Code::InvalidArgument, "QUERY_REQUEST_MALFORMED"),
    );

    imports.wake_message(&wake_message(&store, &import_id)).await.unwrap();
    imports.reconcile().await.unwrap();

    assert_eq!(
        availability(&attachment_of(
            &store.thread_state(BOARD, THREAD).await.unwrap(),
            THREAD,
            ATTACHMENT
        )),
        AttachmentAvailability::ATTACHMENT_AVAILABILITY_PENDING
    );
}

#[tokio::test]
async fn a_sibling_attachment_update_does_not_retry_an_earlier_attachment() {
    let (_server, store, who, imports, files) = harness().await;
    let first = provider_attachment(ATTACHMENT, "F1");
    let second = provider_attachment(OTHER_ATTACHMENT, "F2");
    add_attachments(&store, &who, BOARD, THREAD, vec![first.clone(), second.clone()]).await;
    let first_import = file_import_id("F1").to_string();
    let second_import = file_import_id("F2").to_string();
    for (import_id, attachment) in [(&first_import, ATTACHMENT), (&second_import, OTHER_ATTACHMENT)] {
        files.answer(
            import_id,
            &requester(BOARD, attachment),
            response(
                import_id,
                1,
                failed_status(FetchFailureReason::FETCH_FAILURE_REASON_PROVIDER_UNAVAILABLE),
            ),
        );
    }
    imports
        .attachment_recorded(BOARD, THREAD, THREAD, &first)
        .await
        .unwrap();
    imports
        .attachment_recorded(BOARD, THREAD, THREAD, &second)
        .await
        .unwrap();

    store
        .retry_attachment(BOARD, &who, THREAD, THREAD, ATTACHMENT)
        .await
        .unwrap();
    let first_pending = attachment_of(&store.thread_state(BOARD, THREAD).await.unwrap(), THREAD, ATTACHMENT);
    imports
        .retry_requested(BOARD, THREAD, THREAD, &first_pending)
        .await
        .unwrap();
    store
        .retry_attachment(BOARD, &who, THREAD, THREAD, OTHER_ATTACHMENT)
        .await
        .unwrap();
    let second_pending = attachment_of(
        &store.thread_state(BOARD, THREAD).await.unwrap(),
        THREAD,
        OTHER_ATTACHMENT,
    );
    imports
        .retry_requested(BOARD, THREAD, THREAD, &second_pending)
        .await
        .unwrap();
    assert_eq!(files.retry_attempts().len(), 2);

    files.answer(
        &first_import,
        &requester(BOARD, ATTACHMENT),
        response(
            &first_import,
            2,
            failed_status(FetchFailureReason::FETCH_FAILURE_REASON_PROVIDER_UNAVAILABLE),
        ),
    );
    imports.reconcile().await.unwrap();

    assert_eq!(files.retry_attempts().len(), 2);
    let saved = attachment_of(&store.thread_state(BOARD, THREAD).await.unwrap(), THREAD, ATTACHMENT);
    assert_eq!(
        availability(&saved),
        AttachmentAvailability::ATTACHMENT_AVAILABILITY_UNAVAILABLE
    );
    assert_eq!(saved.settled_attempt, 2);
}

#[tokio::test]
async fn incomplete_files_configuration_fails_startup() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await).await.unwrap();
    let cases = [
        BTreeMap::from([(super::constants::FILES_PRINCIPAL_ENV.to_owned(), "board".to_owned())]),
        BTreeMap::from([(
            super::constants::CONNECTION_PROJECT_ENV.to_owned(),
            "custody".to_owned(),
        )]),
        BTreeMap::from([(super::constants::CONNECTION_ID_ENV.to_owned(), "connection".to_owned())]),
        BTreeMap::from([
            (super::constants::FILES_PRINCIPAL_ENV.to_owned(), "board".to_owned()),
            (
                super::constants::CONNECTION_PROJECT_ENV.to_owned(),
                "custody".to_owned(),
            ),
        ]),
    ];

    for env in cases {
        match AttachmentImports::open(&store, &TestEnv(env)).await {
            Ok(_) => panic!("incomplete Files configuration must fail startup"),
            Err(error) => assert!(error.to_string().contains("BOARD_FILES_CONNECTION")),
        }
    }
}

#[test]
fn files_status_classification_distinguishes_terminal_refusals_from_retryable_faults() {
    for (code, reason) in [
        (Code::FailedPrecondition, "ATTEMPTS_EXHAUSTED"),
        (Code::FailedPrecondition, "PROVIDER_REF_MISMATCH"),
        (Code::InvalidArgument, "QUERY_REQUEST_MALFORMED"),
    ] {
        assert!(is_terminal_failure(&FakeFilesStatus::files(code, reason).error()));
    }
    for (code, reason) in [
        (Code::FailedPrecondition, "FILE_IMPORT_STATE_CORRUPT"),
        (Code::Unavailable, "STORAGE_UNAVAILABLE"),
        (Code::Internal, "HOST_INTERNAL"),
    ] {
        assert!(!is_terminal_failure(&FakeFilesStatus::files(code, reason).error()));
    }
}

#[tokio::test]
async fn invalid_index_requests_are_terminal_instead_of_retried() {
    let (_server, store, who, imports, _files) = harness().await;
    let attachment = provider_attachment(ATTACHMENT, "F1");
    add_attachment(&store, &who, BOARD, THREAD, &attachment).await;
    drain_triggers(&imports).await;
    let key = IndexKey::new("not-a-uuid", BOARD, THREAD, ATTACHMENT);
    imports.index.write_floor(&key, 0).await.unwrap();

    imports.reconcile().await.unwrap();
    imports.wake_message(&wake_message(&store, "not-a-uuid")).await.unwrap();
}
