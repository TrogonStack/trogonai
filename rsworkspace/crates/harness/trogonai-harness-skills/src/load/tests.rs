use std::path::Path;

use futures_executor::block_on;
use trogonai_harness_config::context_limits::{Limit, LimitSource, Resolved};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::{FileSystem, FsError};

use crate::contract::SkillSource;
use crate::diagnostic::{SkillDiagnostic, SkillDiagnosticCause, SkillDiagnosticScope};
use crate::invocation::DISCOVERY_MODEL_NOTICE;
use crate::skill::{Skill, SkillName};

use super::*;

fn limits(chunk: usize, file: usize) -> Limits {
    let mut limits = Limits::default();
    for (name, max) in [(Name::SkillChunkBytes, chunk), (Name::SkillFileBytes, file)] {
        limits.set(
            name,
            Resolved {
                limit: Limit::Bytes(max),
                source: LimitSource::CommandLine,
            },
        );
    }
    limits
}

fn whole_read_limits(file_bytes: usize) -> Limits {
    let mut limits = Limits::default();
    limits.set(
        Name::SkillFileBytes,
        Resolved {
            limit: Limit::Bytes(file_bytes),
            source: LimitSource::CommandLine,
        },
    );
    limits
}

fn entry(path: &str, name: &str) -> Skill {
    Skill::new(
        SkillName::new(name).expect("a name a test wrote"),
        String::from("Deploys things."),
        std::path::PathBuf::from(path),
        SkillSource::WorkspaceShared,
    )
}

fn skill_file(name: &str, body: &str) -> String {
    format!("---\nname: {name}\ndescription: Deploys things.\n---\n\n{body}")
}

fn load(files: &MemoryFileSystem, catalog: Catalog<'_>, request: SkillRequest<'_>, limits: &Limits) -> SkillExecution {
    block_on(load_skill(
        LoadEnv {
            host: SkillHost::new(files, Some(files)),
            tracer: &Tracer::disabled(),
            catalog,
            limits,
            max_tool_result_bytes: Some(OutputLimit { max_bytes: 4096 }),
            authorities: &SymlinkAuthorities::default(),
        },
        request,
    ))
    .expect("readable")
}

fn load_whole(
    files: &MemoryFileSystem,
    catalog: Catalog<'_>,
    location: &Path,
    resource: Option<&str>,
    limits: &Limits,
) -> SkillExecution {
    block_on(load_whole_by_location(
        LoadEnv {
            host: SkillHost::new(files, Some(files)),
            tracer: &Tracer::disabled(),
            catalog,
            limits,
            max_tool_result_bytes: None,
            authorities: &SymlinkAuthorities::default(),
        },
        location,
        resource,
        &CancelToken::new(),
    ))
    .expect("readable")
}

#[test]
fn a_skill_asked_for_by_name_comes_back_as_its_own_file() {
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/deploy/SKILL.md",
        skill_file("deploy", "Press the button.\n"),
    );
    let skills = [entry("/work/.trogonai-agent/skills/deploy", "deploy")];

    let execution = load(
        &files,
        Catalog {
            skills: &skills,
            diagnostics: &[],
        },
        SkillRequest {
            name: "deploy",
            ..SkillRequest::default()
        },
        &limits(4096, 4096),
    );

    assert!(matches!(execution, SkillExecution::Loaded(_)));
    assert!(execution.model_output().contains("Press the button."));
    assert!(
        execution
            .model_output()
            .starts_with("<skill_content name=\"deploy\" resource=\"SKILL.md\"")
    );
}

#[test]
fn a_resource_the_caller_named_is_read_instead_of_the_skill_itself() {
    let files = MemoryFileSystem::new()
        .with_file(
            "/work/.trogonai-agent/skills/deploy/SKILL.md",
            skill_file("deploy", "Press the button.\n"),
        )
        .with_directory("/work/.trogonai-agent/skills/deploy/assets")
        .with_file("/work/.trogonai-agent/skills/deploy/assets/plan.md", "The plan.\n");
    let skills = [entry("/work/.trogonai-agent/skills/deploy", "deploy")];

    let execution = load(
        &files,
        Catalog {
            skills: &skills,
            diagnostics: &[],
        },
        SkillRequest {
            name: "deploy",
            resource: Some("assets/plan.md"),
            ..SkillRequest::default()
        },
        &limits(4096, 4096),
    );

    assert!(execution.model_output().contains("The plan."));
    assert!(!execution.model_output().contains("Press the button."));
}

#[test]
fn a_name_nobody_advertises_is_answered_rather_than_raised() {
    let files = MemoryFileSystem::new();

    let execution = load(
        &files,
        Catalog::default(),
        SkillRequest {
            name: "deploy",
            ..SkillRequest::default()
        },
        &limits(4096, 4096),
    );

    assert!(matches!(execution, SkillExecution::Failure(_)));
    assert!(execution.model_output().contains("deploy"));
}

#[test]
fn a_resource_that_cannot_be_read_is_raised_rather_than_answered() {
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/deploy/SKILL.md",
        skill_file("deploy", "Press the button.\n"),
    );
    let skills = [entry("/work/.trogonai-agent/skills/deploy", "deploy")];

    let failure = block_on(load_skill(
        LoadEnv {
            host: SkillHost::new(&files, Some(&files)),
            tracer: &Tracer::disabled(),
            catalog: Catalog {
                skills: &skills,
                diagnostics: &[],
            },
            limits: &limits(4096, 4096),
            max_tool_result_bytes: None,
            authorities: &SymlinkAuthorities::default(),
        },
        SkillRequest {
            name: "deploy",
            resource: Some("assets/absent.md"),
            ..SkillRequest::default()
        },
    ));

    assert!(failure.is_err());
}

#[test]
fn a_catalog_that_was_not_read_whole_warns_ahead_of_the_skill_that_did_load() {
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/deploy/SKILL.md",
        skill_file("deploy", "Press the button.\n"),
    );
    let skills = [entry("/work/.trogonai-agent/skills/deploy", "deploy")];
    let diagnostics = [SkillDiagnostic::new(
        Path::new("/work/.trogonai-agent/skills/review"),
        SkillSource::WorkspaceShared,
        SkillDiagnosticScope::Candidate,
        SkillDiagnosticCause::Unreadable,
    )];

    let execution = load(
        &files,
        Catalog {
            skills: &skills,
            diagnostics: &diagnostics,
        },
        SkillRequest {
            name: "deploy",
            ..SkillRequest::default()
        },
        &limits(4096, 4096),
    );

    assert!(execution.model_output().starts_with(DISCOVERY_MODEL_NOTICE));
    assert!(
        execution
            .diagnostic_notice()
            .is_some_and(|notice| notice.contains("review"))
    );
}

#[test]
fn a_skill_longer_than_one_chunk_says_where_to_continue_from() {
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/deploy/SKILL.md",
        skill_file("deploy", "first\nsecond\nthird\n"),
    );
    let skills = [entry("/work/.trogonai-agent/skills/deploy", "deploy")];
    let catalog = Catalog {
        skills: &skills,
        diagnostics: &[],
    };

    let first = load(
        &files,
        catalog,
        SkillRequest {
            name: "deploy",
            ..SkillRequest::default()
        },
        &limits(20, 4096),
    );
    assert!(first.model_output().contains("action=\"truncated\""));

    let second = load(
        &files,
        catalog,
        SkillRequest {
            name: "deploy",
            offset: 20,
            ..SkillRequest::default()
        },
        &limits(4096, 4096),
    );
    assert!(second.model_output().contains("offset=\"20\""));
}

#[test]
fn a_whole_read_marks_the_resource_complete_and_includes_everything() {
    let body = format!(
        "BEGIN INSTRUCTIONS\n{}\nCOMPLETE TAIL\n",
        "required step\n".repeat(2000)
    );
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/workflow/SKILL.md",
        skill_file("workflow", &body),
    );
    let skills = [entry("/work/.trogonai-agent/skills/workflow", "workflow")];
    let catalog = Catalog {
        skills: &skills,
        diagnostics: &[],
    };

    let execution = load_whole(
        &files,
        catalog,
        Path::new("/work/.trogonai-agent/skills/workflow"),
        None,
        &whole_read_limits(8 * 1024 * 1024),
    );

    assert!(matches!(execution, SkillExecution::Loaded(_)), "{execution:?}");
    assert!(execution.model_output().contains("complete=\"true\""));
    assert!(execution.model_output().contains("COMPLETE TAIL"));
}

#[test]
fn a_whole_read_at_an_unknown_location_is_a_failure_not_an_error() {
    let files = MemoryFileSystem::new();
    let execution = load_whole(
        &files,
        Catalog::default(),
        Path::new("/missing/workflow"),
        None,
        &limits(4096, 4096),
    );
    assert!(matches!(execution, SkillExecution::Failure(_)));
}

fn skill_with_files() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file(
            "/work/.agents/skills/deploy/SKILL.md",
            skill_file("deploy", "Read references/plan.md first.\n"),
        )
        .with_file("/work/.agents/skills/deploy/references/plan.md", "The plan.\n")
        .with_file("/work/.agents/skills/deploy/scripts/go.sh", "echo go\n")
}

fn load_deploy(resource: Option<&str>, offset: usize, chunk: usize) -> String {
    let skills = [entry("/work/.agents/skills/deploy", "deploy")];
    load(
        &skill_with_files(),
        Catalog {
            skills: &skills,
            diagnostics: &[],
        },
        SkillRequest {
            name: "deploy",
            resource,
            offset,
            ..SkillRequest::default()
        },
        &limits(chunk, 4096),
    )
    .model_output()
    .to_owned()
}

fn load_deploy_whole(max_tool_result_bytes: Option<OutputLimit>) -> SkillExecution {
    let files = skill_with_files();
    let skills = [entry("/work/.agents/skills/deploy", "deploy")];
    block_on(load_whole_by_location(
        LoadEnv {
            host: SkillHost::new(&files, Some(&files)),
            tracer: &Tracer::disabled(),
            catalog: Catalog {
                skills: &skills,
                diagnostics: &[],
            },
            limits: &whole_read_limits(4096),
            max_tool_result_bytes,
            authorities: &SymlinkAuthorities::default(),
        },
        Path::new("/work/.agents/skills/deploy"),
        None,
        &CancelToken::new(),
    ))
    .expect("readable")
}

#[test]
fn loading_a_skill_says_where_its_files_are_after_its_text() {
    let output = load_deploy(None, 0, 4096);

    let body = output.find("Read references/plan.md first.").expect("body");
    let directory = output
        .find("Skill directory: /work/.agents/skills/deploy\n")
        .expect("directory");
    assert!(body < directory, "{output}");
    assert!(output.contains("not the workspace"), "{output}");
    assert!(
        output.contains(
            "<skill_resources>\n  <file>references/plan.md</file>\n  <file>scripts/go.sh</file>\n</skill_resources>\n</skill_content>"
        ),
        "{output}"
    );
}

#[test]
fn a_resource_read_does_not_repeat_where_the_skill_is() {
    let output = load_deploy(Some("references/plan.md"), 0, 4096);

    assert!(output.contains("The plan."), "{output}");
    assert!(!output.contains("Skill directory:"), "{output}");
}

#[test]
fn only_the_first_chunk_of_a_long_skill_says_where_its_files_are() {
    let first = load_deploy(None, 0, 40);
    let second = load_deploy(None, 40, 4096);

    assert!(first.contains("Skill directory:"), "{first}");
    assert!(!second.contains("Skill directory:"), "{second}");
}

#[test]
fn a_whole_read_of_a_skill_also_says_where_its_files_are() {
    let output = load_deploy_whole(None).model_output().to_owned();

    assert!(
        output.contains("Skill directory: /work/.agents/skills/deploy\n"),
        "{output}"
    );
    assert!(output.ends_with("</skill_resources>\n</skill_content>"), "{output}");
}

#[test]
fn a_skill_that_fits_whole_without_the_file_list_still_loads_whole() {
    let read = crate::content::SkillResourceRead::whole(skill_file("deploy", "Read references/plan.md first.\n"));
    let bare = crate::content::skill_whole_content(
        "deploy",
        Path::new("/work/.agents/skills/deploy"),
        "SKILL.md",
        &read,
        &whole_read_limits(4096),
        OutputLimit { max_bytes: usize::MAX },
        "",
    );

    let execution = load_deploy_whole(Some(OutputLimit {
        max_bytes: bare.model_output().len(),
    }));

    assert!(
        matches!(execution, SkillExecution::Loaded(_)),
        "{}",
        execution.model_output()
    );
    assert_eq!(execution.model_output(), bare.model_output());
}

/// Cancels the load the first time anything lists the skill's directory, as
/// a caller would that gives up while the skill's files are being listed.
struct CancelWhileListing {
    inner: MemoryFileSystem,
    cancel: CancelToken,
}

impl CancelWhileListing {
    fn cancel_on_listing(&self, path: &Path) {
        if path == Path::new("/work/.agents/skills/deploy") {
            self.cancel.cancel();
        }
    }
}

#[async_trait::async_trait]
impl FileSystem for CancelWhileListing {
    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        self.inner.read(path).await
    }
    async fn write(&self, path: &Path, contents: &[u8]) -> Result<(), FsError> {
        self.inner.write(path, contents).await
    }
    async fn metadata(&self, path: &Path) -> Result<trogonai_harness_host::Metadata, FsError> {
        self.inner.metadata(path).await
    }
    async fn read_dir(&self, path: &Path) -> Result<Vec<std::path::PathBuf>, FsError> {
        self.cancel_on_listing(path);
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
    async fn canonicalize(&self, path: &Path) -> Result<std::path::PathBuf, FsError> {
        self.inner.canonicalize(path).await
    }
    async fn read_link(&self, path: &Path) -> Result<Option<std::path::PathBuf>, FsError> {
        self.inner.read_link(path).await
    }
    async fn entry_identity(&self, path: &Path) -> Result<trogonai_harness_types::FileIdentity, FsError> {
        self.inner.entry_identity(path).await
    }
}

#[test]
fn a_load_cancelled_while_its_files_are_listed_is_cancelled() {
    let cancel = CancelToken::new();
    let files = CancelWhileListing {
        inner: skill_with_files(),
        cancel: cancel.clone(),
    };
    let skills = [entry("/work/.agents/skills/deploy", "deploy")];

    let outcome = block_on(load_whole_by_location(
        LoadEnv {
            host: SkillHost::new(&files, Some(&files.inner)),
            tracer: &Tracer::disabled(),
            catalog: Catalog {
                skills: &skills,
                diagnostics: &[],
            },
            limits: &whole_read_limits(4096),
            max_tool_result_bytes: Some(OutputLimit { max_bytes: 4096 }),
            authorities: &SymlinkAuthorities::default(),
        },
        Path::new("/work/.agents/skills/deploy"),
        None,
        &cancel,
    ));

    assert!(cancel.is_cancelled(), "the listing never ran, so this proves nothing");
    assert!(matches!(outcome, Err(SkillResourceError::Cancelled)), "{outcome:?}");
}
