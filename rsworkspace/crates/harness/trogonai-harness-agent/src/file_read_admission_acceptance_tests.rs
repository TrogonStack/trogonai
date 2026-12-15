use super::*;

use std::any::Any;
use std::path::{Path, PathBuf};

use trogonai_harness_contracts::{PermissionAction, PermissionMode};
use trogonai_harness_host::memory::{MemoryFileSystem, OfflineTransport};
use trogonai_harness_host::{
    Child, ChildEntry, Directory, DirectoryBatch, DirectoryEntryLimit, DirectoryTree, EntryState, FilePermissions,
    FileSystem, FinalSymlinkPolicy, FsError, HandlePathUnavailableError, Host, Metadata, NoSecretStore, NoUrlOpener,
    OpenedRegularFile, StagedFile,
};
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::rule::{PermissionRule, PermissionRuleSet};
use trogonai_harness_types::FileIdentity;

use super::{FileTaskPolicy, run_admitted_file_task};

const INSIDE: &str = "/w/pkg/public.txt";
const OUTSIDE: &str = "/outside/secret.txt";
const LINK: &str = "/w/pkg/secret-link";
const PUBLIC: &str = "visible workspace body\n";
const SECRET: &str = "denied-secret-body-7fbc\n";

#[derive(Clone, Debug, Default)]
pub(super) struct ReadEvidence {
    pub listed: Vec<PathBuf>,
    pub bounded_listings: Vec<(PathBuf, DirectoryEntryLimit)>,
    pub probes: Vec<PathBuf>,
    pub path_reads: Vec<PathBuf>,
    pub child_reads: Vec<PathBuf>,
    pub opened: Vec<(PathBuf, FinalSymlinkPolicy)>,
    pub held_reads: Vec<(PathBuf, u64, usize)>,
}

pub(super) struct ObservedFiles {
    pub files: MemoryFileSystem,
    pub evidence: Arc<Mutex<ReadEvidence>>,
}

#[async_trait]
impl FileSystem for ObservedFiles {
    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        self.evidence.lock().unwrap().path_reads.push(path.to_path_buf());
        self.files.read(path).await
    }

    async fn write(&self, path: &Path, bytes: &[u8]) -> Result<(), FsError> {
        self.files.write(path, bytes).await
    }

    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        self.evidence.lock().unwrap().probes.push(path.to_path_buf());
        self.files.metadata(path).await
    }

    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, FsError> {
        self.evidence.lock().unwrap().listed.push(path.to_path_buf());
        self.files.read_dir(path).await
    }

    async fn read_dir_bounded(&self, path: &Path, limit: DirectoryEntryLimit) -> Result<DirectoryBatch, FsError> {
        {
            let mut evidence = self.evidence.lock().unwrap();
            evidence.listed.push(path.to_path_buf());
            evidence.bounded_listings.push((path.to_path_buf(), limit));
        }
        self.files.read_dir_bounded(path, limit).await
    }

    async fn remove(&self, path: &Path) -> Result<(), FsError> {
        self.files.remove(path).await
    }

    async fn remove_dir(&self, path: &Path) -> Result<(), FsError> {
        self.files.remove_dir(path).await
    }

    async fn create_dir_all(&self, path: &Path) -> Result<(), FsError> {
        self.files.create_dir_all(path).await
    }

    async fn rename(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        self.files.rename(from, to).await
    }

    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        self.evidence.lock().unwrap().probes.push(path.to_path_buf());
        self.files.canonicalize(path).await
    }

    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, FsError> {
        self.evidence.lock().unwrap().probes.push(path.to_path_buf());
        self.files.read_link(path).await
    }

    async fn entry_identity(&self, path: &Path) -> Result<FileIdentity, FsError> {
        self.evidence.lock().unwrap().probes.push(path.to_path_buf());
        self.files.entry_identity(path).await
    }
}

#[async_trait]
impl DirectoryTree for ObservedFiles {
    async fn root(&self) -> Result<Box<dyn Directory>, FsError> {
        Ok(Box::new(ObservedDirectory {
            inner: self.files.root().await?,
            path: PathBuf::from("/"),
            evidence: Arc::clone(&self.evidence),
        }))
    }
}

struct ObservedDirectory {
    inner: Box<dyn Directory>,
    path: PathBuf,
    evidence: Arc<Mutex<ReadEvidence>>,
}

impl ObservedDirectory {
    fn wrapping(&self, inner: Box<dyn Directory>, path: PathBuf) -> Box<dyn Directory> {
        Box::new(Self {
            inner,
            path,
            evidence: Arc::clone(&self.evidence),
        })
    }
}

#[async_trait]
impl Directory for ObservedDirectory {
    fn as_any(&self) -> &dyn Any {
        self.inner.as_any()
    }

    async fn duplicate(&self) -> Result<Box<dyn Directory>, FsError> {
        Ok(self.wrapping(self.inner.duplicate().await?, self.path.clone()))
    }

    async fn open_child(&self, name: &str) -> Result<Child, FsError> {
        self.evidence.lock().unwrap().probes.push(self.path.join(name));
        Ok(match self.inner.open_child(name).await? {
            Child::Directory(inner) => Child::Directory(self.wrapping(inner, self.path.join(name))),
            Child::SymLink => Child::SymLink,
        })
    }

    async fn child_identity(&self, name: &str) -> Result<FileIdentity, FsError> {
        self.evidence.lock().unwrap().probes.push(self.path.join(name));
        self.inner.child_identity(name).await
    }

    async fn read_child_link(&self, name: &str) -> Result<PathBuf, FsError> {
        self.evidence.lock().unwrap().probes.push(self.path.join(name));
        self.inner.read_child_link(name).await
    }

    async fn children(&self) -> Result<Vec<ChildEntry>, FsError> {
        self.evidence.lock().unwrap().listed.push(self.path.clone());
        self.inner.children().await
    }

    async fn children_bounded(
        &self,
        limit: trogonai_harness_host::DirectoryEntryLimit,
    ) -> Result<trogonai_harness_host::DirectoryChildrenBatch, FsError> {
        self.evidence.lock().unwrap().listed.push(self.path.clone());
        self.inner.children_bounded(limit).await
    }

    async fn read_child_prefix(&self, name: &str, limit: usize) -> Result<Vec<u8>, FsError> {
        self.evidence.lock().unwrap().child_reads.push(self.path.join(name));
        self.inner.read_child_prefix(name, limit).await
    }

    async fn open_read_only_regular(
        &self,
        path: &Path,
        policy: FinalSymlinkPolicy,
    ) -> Result<Box<dyn OpenedRegularFile>, FsError> {
        self.evidence.lock().unwrap().opened.push((path.to_path_buf(), policy));
        let inner = self.inner.open_read_only_regular(path, policy).await?;
        Ok(Box::new(ObservedFile {
            inner,
            path: path.to_path_buf(),
            evidence: Arc::clone(&self.evidence),
        }))
    }

    async fn identity(&self) -> Result<FileIdentity, FsError> {
        self.inner.identity().await
    }

    async fn child_state(&self, name: &str) -> Result<EntryState, FsError> {
        self.evidence.lock().unwrap().probes.push(self.path.join(name));
        self.inner.child_state(name).await
    }

    async fn create_child_dir(&self, name: &str) -> Result<(), FsError> {
        self.inner.create_child_dir(name).await
    }

    async fn remove_child_dir(&self, name: &str) -> Result<(), FsError> {
        self.inner.remove_child_dir(name).await
    }

    async fn remove_child_file(&self, name: &str) -> Result<(), FsError> {
        self.inner.remove_child_file(name).await
    }

    async fn create_child_file(
        &self,
        name: &str,
        permissions: FilePermissions,
    ) -> Result<Box<dyn StagedFile>, FsError> {
        self.inner.create_child_file(name, permissions).await
    }

    async fn rename_child(&self, from: &str, to: &str) -> Result<(), FsError> {
        self.inner.rename_child(from, to).await
    }

    async fn rename_child_to(
        &self,
        from: &str,
        destination: &dyn Directory,
        to: &str,
        replace: bool,
    ) -> Result<(), FsError> {
        self.inner.rename_child_to(from, destination, to, replace).await
    }
}

struct ObservedFile {
    inner: Box<dyn OpenedRegularFile>,
    path: PathBuf,
    evidence: Arc<Mutex<ReadEvidence>>,
}

#[async_trait]
impl OpenedRegularFile for ObservedFile {
    async fn metadata(&self) -> Result<Metadata, FsError> {
        self.inner.metadata().await
    }

    async fn read_range(&self, offset: u64, limit: usize) -> Result<Vec<u8>, FsError> {
        self.evidence
            .lock()
            .unwrap()
            .held_reads
            .push((self.path.clone(), offset, limit));
        let bytes = self.inner.read_range(offset, limit).await?;
        Ok(bytes)
    }

    async fn state(&self) -> Result<EntryState, FsError> {
        self.inner.state().await
    }

    async fn path_evidence(&self) -> Result<PathBuf, HandlePathUnavailableError> {
        self.inner.path_evidence().await
    }
}

#[derive(Clone, Copy)]
enum ReadScenario {
    Traversal,
    ExternalLink,
    AbsoluteExternal,
    Workspace,
    GrantedExternal,
}

impl ReadScenario {
    fn path(self) -> &'static str {
        match self {
            Self::Traversal | Self::GrantedExternal => "../outside/secret.txt",
            Self::ExternalLink => "pkg/secret-link",
            Self::AbsoluteExternal => OUTSIDE,
            Self::Workspace => "pkg/public.txt",
        }
    }

    fn allowed(self) -> bool {
        matches!(self, Self::Workspace | Self::GrantedExternal)
    }

    fn expected(self) -> &'static str {
        if matches!(self, Self::Workspace) {
            PUBLIC
        } else {
            SECRET
        }
    }

    fn assert_history(self, messages: &[Message], denial_status: trogonai_harness_types::ToolStatus) {
        let calls: Vec<_> = messages
            .iter()
            .filter_map(|message| match message {
                Message::Assistant { tool_calls, .. } if !tool_calls.is_empty() => Some(tool_calls),
                _ => None,
            })
            .collect();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].len(), 1);
        assert_eq!(calls[0][0].id.as_str(), "scoped-read");
        assert_eq!(calls[0][0].name.as_str(), "read_file");
        let results: Vec<_> = messages
            .iter()
            .filter_map(|message| match message {
                Message::ToolResult {
                    tool_call_id,
                    tool_name,
                    status,
                    content,
                    ..
                } => {
                    assert_eq!(tool_call_id.as_str(), "scoped-read");
                    assert_eq!(tool_name.as_str(), "read_file");
                    Some((*status, content))
                }
                _ => None,
            })
            .collect();
        assert_eq!(results.len(), 1);
        let (status, content) = results[0];
        if self.allowed() {
            assert_eq!(status, trogonai_harness_types::ToolStatus::Success, "{content}");
            assert!(content.contains(self.expected().trim()), "{content}");
        } else {
            if matches!(self, Self::ExternalLink) {
                assert_eq!(status, trogonai_harness_types::ToolStatus::Error, "{content}");
                assert_eq!(content, "Path is outside the workspace: pkg/secret-link");
            } else {
                assert_eq!(status, denial_status, "{content}");
                assert!(trogonai_harness_contracts::is_permission_denied(content), "{content}");
                let refusal: serde_json::Value = serde_json::from_str(content).unwrap();
                assert_eq!(refusal["error"]["reason"], "policy_denied");
            }
            assert!(!serde_json::to_string(messages).unwrap().contains(SECRET.trim()));
        }
    }
}

struct ReadProvider {
    scenario: ReadScenario,
    requests: Mutex<Vec<ProviderRequest>>,
}

#[async_trait]
impl StreamProvider for ReadProvider {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let mut requests = self.requests.lock().unwrap();
        assert!(requests.len() < 2, "read settles without a blind retry");
        assert!(request.tools.iter().any(|tool| tool.name.as_str() == "read_file"));
        let completion = if requests.is_empty() {
            ProviderCompletion {
                tool_calls: vec![trogonai_harness_types::ToolCall::local(
                    trogonai_harness_types::ToolCallId::new("scoped-read").unwrap(),
                    ToolName::new("read_file").unwrap(),
                    serde_json::json!({"path":self.scenario.path()}).to_string(),
                )],
                ..answering(None, FinishReason::ToolCalls)
            }
        } else {
            assert!(request.messages.starts_with(&requests[0].messages));
            self.scenario
                .assert_history(&request.messages, trogonai_harness_types::ToolStatus::Denied);
            answering(
                Some("The requested read was checked against the permitted scope."),
                FinishReason::Stop,
            )
        };
        requests.push(request);
        Ok(Box::pin(futures_util::stream::iter([Ok(StreamEvent::Finished(
            Box::new(completion),
        ))])))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn run_read(scenario: ReadScenario) {
    let mut rig = Rig::new();
    rig.scope = Scope::interactive("/w");
    let config = a_config();
    let mut job = a_named_job();
    job.permission.mode = PermissionMode::Ask;
    job.prompt = "Read the requested file only if the current permission permits it.".into();
    let files = MemoryFileSystem::new()
        .with_file(INSIDE, PUBLIC)
        .with_file(OUTSIDE, SECRET)
        .with_link(LINK, OUTSIDE);
    let before = files.paths();
    let evidence = Arc::new(Mutex::new(ReadEvidence::default()));
    let observed = Arc::new(ObservedFiles {
        files: files.clone(),
        evidence: Arc::clone(&evidence),
    });
    rig.registry = crate::turn_execution::tests::registry_with_file_tools_over(&observed, "/w");
    let host = Host::builder(
        trogonai_harness_host::Capabilities::SANDBOXED,
        Arc::new(trogonai_harness_host::memory::FixedClock::new()),
        Arc::clone(&observed) as Arc<dyn FileSystem>,
        Arc::new(OfflineTransport),
        Arc::new(NoSecretStore),
        Arc::new(NoUrlOpener),
    )
    .with_directories(Arc::clone(&observed) as Arc<dyn DirectoryTree>)
    .build();
    let mut rules = vec![
        PermissionRule::new("*", "*", PermissionAction::Deny),
        PermissionRule::new("read", "pkg/**", PermissionAction::Allow),
    ];
    let mut grants = SessionGrants::new();
    if matches!(scenario, ReadScenario::GrantedExternal) {
        rules.push(PermissionRule::new("read", OUTSIDE, PermissionAction::Ask));
        grants.allow_call(&ToolName::new("read_file").unwrap(), OUTSIDE);
    }
    let provider = Arc::new(ReadProvider {
        scenario,
        requests: Mutex::default(),
    });
    let committed = run_admitted_file_task(
        &rig,
        &config,
        &job,
        &files,
        provider.clone(),
        FileTaskPolicy {
            host,
            directories: observed,
            rules: PermissionRuleSet::new(rules),
            grants,
        },
    );
    assert_eq!(provider.requests.lock().unwrap().len(), 2);
    assert_eq!(committed, 0);
    assert_eq!(files.paths(), before);
    assert_eq!(files.snapshot(INSIDE).as_deref(), Some(PUBLIC));
    assert_eq!(files.snapshot(OUTSIDE).as_deref(), Some(SECRET));
    assert_eq!(
        futures_executor::block_on(files.read_link(Path::new(LINK))).unwrap(),
        Some(PathBuf::from(OUTSIDE))
    );
    let observed = evidence.lock().unwrap();
    assert!(
        observed.path_reads.is_empty(),
        "no fallback path byte reads: {observed:?}"
    );
    assert!(observed.child_reads.is_empty(), "no child byte reads: {observed:?}");
    if scenario.allowed() {
        let expected = if matches!(scenario, ReadScenario::Workspace) {
            INSIDE
        } else {
            OUTSIDE
        };
        // The gate holds the file it judged. A read outside the workspace is
        // served from that held file alone. Inside the workspace the read
        // component walks the workspace one directory handle at a time, links
        // refused, and opens the file by its own name there: the same file,
        // never followed through a link.
        let (opened, read_from): (Vec<(PathBuf, FinalSymlinkPolicy)>, &[&Path]) =
            if matches!(scenario, ReadScenario::Workspace) {
                (
                    vec![
                        (PathBuf::from(expected), FinalSymlinkPolicy::NoFollow),
                        (
                            PathBuf::from(Path::new(expected).file_name().unwrap()),
                            FinalSymlinkPolicy::NoFollow,
                        ),
                    ],
                    &[Path::new(expected), Path::new(Path::new(expected).file_name().unwrap())],
                )
            } else {
                (
                    vec![(PathBuf::from(expected), FinalSymlinkPolicy::NoFollow)],
                    &[Path::new(expected)],
                )
            };
        assert_eq!(observed.opened, opened);
        assert!(!observed.held_reads.is_empty());
        assert!(
            observed
                .held_reads
                .iter()
                .all(|(path, _, _)| read_from.contains(&path.as_path())),
            "{observed:?}"
        );
    } else {
        assert!(
            observed.opened.is_empty(),
            "denied read never opens held file: {observed:?}"
        );
        assert!(
            observed.held_reads.is_empty(),
            "denied read never consumes held bytes: {observed:?}"
        );
        assert!(!rig.said.text().contains(SECRET.trim()));
    }
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    let encoded = trogonai_harness_session::durable_turn_json(&finished[0].turn);
    if !scenario.allowed() {
        assert!(!encoded.to_string().contains(SECRET.trim()));
    }
    let restored = trogonai_harness_session::parse_durable_turn(&encoded).unwrap();
    let execution = match &restored {
        HistoryTurn::Assistant(answer) => &answer.execution,
        _ => panic!("final answer preserves the scoped result"),
    };
    assert!(
        execution
            .tool_steps
            .iter()
            .flat_map(|step| &step.tool_results)
            .all(|result| result.memory.committed_file().is_none())
    );
    let mut history = Vec::new();
    trogonai_harness_session::append_history_messages(&mut history, &[restored]);
    scenario.assert_history(&history, trogonai_harness_types::ToolStatus::Denied);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_relative_read_cannot_traverse_to_a_denied_external_file() {
    run_read(ReadScenario::Traversal);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn a_workspace_symlink_cannot_read_a_denied_external_file() {
    run_read(ReadScenario::ExternalLink);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_absolute_external_read_is_denied_before_opening_or_reading_bytes() {
    run_read(ReadScenario::AbsoluteExternal);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_allowed_workspace_read_reaches_the_real_held_file() {
    run_read(ReadScenario::Workspace);
}

#[test]
#[cfg_attr(
    trogonai_missing_tool_components,
    ignore = "needs the tool components; run mise run harness:components"
)]
fn an_explicit_session_grant_permits_the_requested_external_read() {
    run_read(ReadScenario::GrantedExternal);
}
