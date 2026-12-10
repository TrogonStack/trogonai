//! Selected resources stay bound to the primary skill identity after reading.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_config::Limits;
use trogonai_harness_host::fs::{FileSystem, FsError, Metadata};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::{CancelToken, Tracer};
use trogonai_harness_skills::invocation::{Catalog, SkillExecution};
use trogonai_harness_skills::load::{LoadEnv, SkillRequest, load_skill, load_whole_by_location};
use trogonai_harness_skills::resource::SkillResourceError;
use trogonai_harness_skills::{Skill, SkillName, SkillSource, SymlinkAuthorities};
use trogonai_harness_types::FileIdentity;

const DIRECTORY: &str = "/workspace/.trogonai-agent/skills/procedure";
const PRIMARY: &str = "/workspace/.trogonai-agent/skills/procedure/SKILL.md";
const RESOURCE: &str = "/workspace/.trogonai-agent/skills/procedure/reference.md";

fn primary(name: &str) -> String {
    format!("---\nname: {name}\ndescription: Review the selected procedure.\n---\nRead reference.md.\n")
}

struct ChangingPrimary {
    inner: MemoryFileSystem,
    replacement: Mutex<Option<Vec<u8>>>,
    resource_reads: AtomicUsize,
    post_read_cancel: Option<CancelToken>,
}

impl ChangingPrimary {
    fn new(replacement: Option<Vec<u8>>) -> Self {
        Self {
            inner: MemoryFileSystem::new()
                .with_file(PRIMARY, primary("procedure"))
                .with_file(RESOURCE, "Required procedure resource.\n"),
            replacement: Mutex::new(replacement),
            resource_reads: AtomicUsize::new(0),
            post_read_cancel: None,
        }
    }
}

#[async_trait]
impl FileSystem for ChangingPrimary {
    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        self.inner.read(path).await
    }

    async fn read_prefix(&self, path: &Path, limit: usize) -> Result<Vec<u8>, FsError> {
        let bytes = self.inner.read_prefix(path, limit).await?;
        if path == Path::new(PRIMARY)
            && self.resource_reads.load(Ordering::SeqCst) > 0
            && let Some(cancel) = &self.post_read_cancel
        {
            cancel.cancel();
        }
        Ok(bytes)
    }

    async fn read_range(&self, path: &Path, offset: u64, len: usize) -> Result<Vec<u8>, FsError> {
        if path == Path::new(RESOURCE) {
            self.resource_reads.fetch_add(1, Ordering::SeqCst);
            let replacement = self.replacement.lock().unwrap().take();
            if let Some(replacement) = replacement {
                self.inner.write(Path::new(PRIMARY), &replacement).await?;
            }
        }
        self.inner.read_range(path, offset, len).await
    }

    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        self.inner.metadata(path).await
    }

    async fn write(&self, path: &Path, contents: &[u8]) -> Result<(), FsError> {
        self.inner.write(path, contents).await
    }

    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, FsError> {
        self.inner.read_dir(path).await
    }

    async fn remove(&self, path: &Path) -> Result<(), FsError> {
        self.inner.remove(path).await
    }

    async fn remove_dir(&self, path: &Path) -> Result<(), FsError> {
        self.inner.remove_dir(path).await
    }

    async fn create_dir_all(&self, path: &Path) -> Result<(), FsError> {
        self.inner.create_dir_all(path).await
    }

    async fn rename(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        self.inner.rename(from, to).await
    }

    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        self.inner.canonicalize(path).await
    }

    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, FsError> {
        self.inner.read_link(path).await
    }

    async fn entry_identity(&self, path: &Path) -> Result<FileIdentity, FsError> {
        self.inner.entry_identity(path).await
    }
}

fn load(files: &ChangingPrimary, whole: bool) -> Result<SkillExecution, SkillResourceError> {
    load_with_cancel(files, whole, &CancelToken::new())
}

fn load_with_cancel(
    files: &ChangingPrimary,
    whole: bool,
    cancel: &CancelToken,
) -> Result<SkillExecution, SkillResourceError> {
    let skills = [Skill::new(
        SkillName::new("procedure").expect("name"),
        "Review the selected procedure.".into(),
        PathBuf::from(DIRECTORY),
        SkillSource::WorkspaceShared,
    )];
    let limits = Limits::default();
    let tracer = Tracer::disabled();
    let authorities = SymlinkAuthorities::default();
    let env = LoadEnv {
        files,
        tracer: &tracer,
        catalog: Catalog {
            skills: &skills,
            diagnostics: &[],
        },
        limits: &limits,
        max_tool_result_bytes: None,
        authorities: &authorities,
    };
    if whole {
        block_on(load_whole_by_location(
            env,
            Path::new(DIRECTORY),
            Some("reference.md"),
            cancel,
        ))
    } else {
        block_on(load_skill(
            env,
            SkillRequest {
                name: "procedure",
                location: Some(Path::new(DIRECTORY)),
                resource: Some("reference.md"),
                offset: 0,
            },
        ))
    }
}

fn assert_primary_change_is_rejected(replacement: Vec<u8>) {
    let outcomes = [false, true].map(|whole| {
        let files = ChangingPrimary::new(Some(replacement.clone()));
        let result = load(&files, whole);
        assert!(files.resource_reads.load(Ordering::SeqCst) > 0);
        (whole, result)
    });
    assert!(
        outcomes
            .iter()
            .all(|(_, result)| matches!(result, Err(SkillResourceError::ResourceChanged))),
        "a changed primary must not authorize a resource load in either mode: {outcomes:?}"
    );
}

#[test]
fn a_resource_cannot_load_under_a_primary_identity_changed_during_its_read() {
    assert_primary_change_is_rejected(primary("different-procedure").into_bytes());
}

#[test]
fn a_resource_cannot_load_when_its_primary_becomes_malformed_during_its_read() {
    assert_primary_change_is_rejected(b"---\nname: [\n---\ninvalid metadata\n".to_vec());
}

#[test]
fn a_cancelled_whole_resource_load_stops_before_reading_the_resource() {
    let files = ChangingPrimary::new(None);
    let cancel = CancelToken::new();
    cancel.cancel();

    let result = load_with_cancel(&files, true, &cancel);

    assert!(matches!(result, Err(SkillResourceError::Cancelled)));
    assert_eq!(files.resource_reads.load(Ordering::SeqCst), 0);
}

#[test]
fn cancellation_during_post_read_revalidation_cannot_publish_a_loaded_resource() {
    let cancel = CancelToken::new();
    let mut files = ChangingPrimary::new(None);
    files.post_read_cancel = Some(cancel.clone());

    let result = load_with_cancel(&files, true, &cancel);

    assert!(cancel.is_cancelled());
    assert!(files.resource_reads.load(Ordering::SeqCst) > 0);
    assert!(matches!(result, Err(SkillResourceError::Cancelled)));
}

#[test]
fn an_unchanged_primary_keeps_chunk_and_whole_resources_deliverable() {
    for whole in [false, true] {
        let files = ChangingPrimary::new(None);

        let result = load(&files, whole).expect("unchanged skill remains readable");

        assert!(files.resource_reads.load(Ordering::SeqCst) > 0);
        assert!(matches!(result, SkillExecution::Loaded(_)));
        assert!(result.model_output().contains("Required procedure resource."));
        assert!(result.model_output().contains("resource=\"reference.md\""));
    }
}
