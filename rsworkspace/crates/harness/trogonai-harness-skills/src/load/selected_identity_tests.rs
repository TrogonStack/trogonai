//! Selected resources stay bound to the primary skill identity after reading.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;
use crate::contract::SkillSource;
use crate::hooked_directories::{HandleUse, HookedDirectories};
use crate::skill::{Skill, SkillName};

const DIRECTORY: &str = "/workspace/.trogonai-agent/skills/procedure";
const PRIMARY: &str = "/workspace/.trogonai-agent/skills/procedure/SKILL.md";
const RESOURCE: &str = "/workspace/.trogonai-agent/skills/procedure/reference.md";

fn primary(name: &str) -> String {
    format!("---\nname: {name}\ndescription: Review the selected procedure.\n---\nRead reference.md.\n")
}

struct ChangingPrimary {
    files: MemoryFileSystem,
    directories: HookedDirectories,
    resource_reads: Arc<AtomicUsize>,
}

impl ChangingPrimary {
    /// Puts `replacement` where the primary was once the resource is being read,
    /// and raises `post_read_cancel` once the primary is read after that.
    fn new(replacement: Option<Vec<u8>>, post_read_cancel: Option<CancelToken>) -> Self {
        let files = MemoryFileSystem::new()
            .with_file(PRIMARY, primary("procedure"))
            .with_file(RESOURCE, "Required procedure resource.\n");
        let resource_reads = Arc::new(AtomicUsize::new(0));
        let directories = HookedDirectories::new(&files, {
            let files = files.clone();
            let replacement = Mutex::new(replacement);
            let resource_reads = Arc::clone(&resource_reads);
            move |event| {
                let HandleUse::Reading(path, _) = event else { return };
                if path == Path::new(RESOURCE) {
                    resource_reads.fetch_add(1, Ordering::SeqCst);
                    if let Some(replacement) = replacement.lock().unwrap().take() {
                        let _ = files.clone().with_bytes(PRIMARY, replacement);
                    }
                } else if path == Path::new(PRIMARY)
                    && resource_reads.load(Ordering::SeqCst) > 0
                    && let Some(cancel) = &post_read_cancel
                {
                    cancel.cancel();
                }
            }
        });
        Self {
            files,
            directories,
            resource_reads,
        }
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
        host: SkillHost::new(&files.files, Some(&files.directories)),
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
        let files = ChangingPrimary::new(Some(replacement.clone()), None);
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
    let files = ChangingPrimary::new(None, None);
    let cancel = CancelToken::new();
    cancel.cancel();

    let result = load_with_cancel(&files, true, &cancel);

    assert!(matches!(result, Err(SkillResourceError::Cancelled)));
    assert_eq!(files.resource_reads.load(Ordering::SeqCst), 0);
}

#[test]
fn cancellation_during_post_read_revalidation_cannot_publish_a_loaded_resource() {
    let cancel = CancelToken::new();
    let files = ChangingPrimary::new(None, Some(cancel.clone()));

    let result = load_with_cancel(&files, true, &cancel);

    assert!(cancel.is_cancelled());
    assert!(files.resource_reads.load(Ordering::SeqCst) > 0);
    assert!(matches!(result, Err(SkillResourceError::Cancelled)));
}

#[test]
fn an_unchanged_primary_keeps_chunk_and_whole_resources_deliverable() {
    for whole in [false, true] {
        let files = ChangingPrimary::new(None, None);

        let result = load(&files, whole).expect("unchanged skill remains readable");

        assert!(files.resource_reads.load(Ordering::SeqCst) > 0);
        assert!(matches!(result, SkillExecution::Loaded(_)));
        assert!(result.model_output().contains("Required procedure resource."));
        assert!(result.model_output().contains("resource=\"reference.md\""));
    }
}
