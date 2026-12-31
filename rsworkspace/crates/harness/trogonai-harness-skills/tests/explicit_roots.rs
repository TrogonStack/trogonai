//! Integration tests for explicit bounded skill root discovery.
#![allow(clippy::expect_used)]

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_config::context_limits::Limits;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::{
    DirectoryBatch, DirectoryEntryLimit, FileReadLimit, FileSystem, FsError, Metadata, Tracer,
};
use trogonai_harness_skills::{
    Catalog, InvalidMetadataCause, LoadEnv, RootPolicy, SkillCandidateOpening, SkillDiagnosticCause,
    SkillDiagnosticScope, SkillExecution, SkillHost, SkillRequest, SkillRoot, SkillSource, SymlinkAuthorities,
    load_explicit_skill_roots, load_skill, load_visible_skills, open_validated_skill_candidate,
};
use trogonai_harness_types::FileIdentity;

struct ConfinedFiles {
    allowed_root: PathBuf,
    inner: MemoryFileSystem,
}

impl ConfinedFiles {
    fn check(&self, path: &Path) -> Result<(), FsError> {
        if path.starts_with(&self.allowed_root) {
            Ok(())
        } else {
            Err(FsError::PermissionDenied(path.to_path_buf()))
        }
    }
}

#[async_trait]
impl FileSystem for ConfinedFiles {
    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        self.check(path)?;
        self.inner.read(path).await
    }
    async fn read_prefix(&self, path: &Path, limit: usize) -> Result<Vec<u8>, FsError> {
        self.check(path)?;
        self.inner.read_prefix(path, limit).await
    }
    async fn read_prefix_bounded(&self, path: &Path, limit: FileReadLimit) -> Result<Vec<u8>, FsError> {
        self.check(path)?;
        self.inner.read_prefix_bounded(path, limit).await
    }
    async fn read_range(&self, path: &Path, offset: u64, len: usize) -> Result<Vec<u8>, FsError> {
        self.check(path)?;
        self.inner.read_range(path, offset, len).await
    }
    async fn read_range_bounded(&self, path: &Path, offset: u64, limit: FileReadLimit) -> Result<Vec<u8>, FsError> {
        self.check(path)?;
        self.inner.read_range_bounded(path, offset, limit).await
    }
    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        self.check(path)?;
        self.inner.metadata(path).await
    }
    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, FsError> {
        self.check(path)?;
        self.inner.read_dir(path).await
    }
    async fn read_dir_bounded(&self, path: &Path, limit: DirectoryEntryLimit) -> Result<DirectoryBatch, FsError> {
        self.check(path)?;
        self.inner.read_dir_bounded(path, limit).await
    }
    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        self.check(path)?;
        self.inner.canonicalize(path).await
    }
    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, FsError> {
        self.check(path)?;
        self.inner.read_link(path).await
    }
    async fn entry_identity(&self, path: &Path) -> Result<FileIdentity, FsError> {
        self.check(path)?;
        self.inner.entry_identity(path).await
    }
    async fn write(&self, path: &Path, _contents: &[u8]) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(path.to_path_buf()))
    }
    async fn append(&self, path: &Path, _contents: &[u8]) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(path.to_path_buf()))
    }
    async fn remove(&self, path: &Path) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(path.to_path_buf()))
    }
    async fn remove_dir(&self, path: &Path) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(path.to_path_buf()))
    }
    async fn create_dir_all(&self, path: &Path) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(path.to_path_buf()))
    }
    async fn rename(&self, from: &Path, _to: &Path) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(from.to_path_buf()))
    }
    async fn copy_permissions(&self, from: &Path, _to: &Path) -> Result<(), FsError> {
        Err(FsError::PermissionDenied(from.to_path_buf()))
    }
}

fn explicit_root(path: &str) -> SkillRoot {
    SkillRoot {
        path: PathBuf::from(path),
        source: SkillSource::WorkspaceShared,
        read_authority: None,
    }
}

#[test]
fn explicit_roots_discover_only_declared_roots_and_ignore_workspace_and_home_conventions() {
    let files = MemoryFileSystem::new()
        .with_file(
            "/host-skills/allowed/SKILL.md",
            "---\nname: allowed\ndescription: Explicit host skill\n---\n\nDo the work.\n",
        )
        .with_file(
            "/work/.trogonai-agent/skills/implicit-workspace/SKILL.md",
            "---\nname: implicit-workspace\ndescription: Must stay hidden\n---\n\nHidden.\n",
        )
        .with_file(
            "/home/dev/.trogonai-agent/skills/implicit-home/SKILL.md",
            "---\nname: implicit-home\ndescription: Must stay hidden\n---\n\nHidden.\n",
        );

    let discovery = block_on(load_explicit_skill_roots(
        SkillHost::new(&files, Some(&files)),
        &[explicit_root("/host-skills"), explicit_root("/host-skills")],
    ));

    assert!(discovery.diagnostics.is_empty());
    assert_eq!(discovery.skills.len(), 1);
    assert_eq!(discovery.skills[0].name().as_str(), "allowed");
    assert_eq!(discovery.skills[0].description(), "Explicit host skill");
}

#[test]
fn explicit_roots_work_under_a_filesystem_confined_strictly_to_the_root() {
    let inner = MemoryFileSystem::new()
        .with_file(
            "/confined/skills/review/SKILL.md",
            "---\nname: review\ndescription: Bounded review\n---\n\nChecklist.\n",
        )
        .with_file(
            "/outside/secret/SKILL.md",
            "---\nname: secret\ndescription: Outside\n---\n\nSecret.\n",
        )
        .with_link("/confined/skills/escaped", "/outside/secret");
    let confined = ConfinedFiles {
        allowed_root: PathBuf::from("/confined/skills"),
        inner: inner.clone(),
    };
    let host = SkillHost::new(&confined, Some(&inner));

    let discovery = block_on(load_explicit_skill_roots(host, &[explicit_root("/confined/skills")]));
    assert!(discovery.diagnostics.is_empty());
    assert_eq!(discovery.skills.len(), 1);
    assert_eq!(discovery.skills[0].name().as_str(), "review");

    let opening = block_on(open_validated_skill_candidate(host, &discovery.skills[0]));
    assert!(matches!(opening, SkillCandidateOpening::Current { .. }));

    let loaded = block_on(load_skill(
        LoadEnv {
            host,
            tracer: &Tracer::disabled(),
            catalog: Catalog {
                skills: &discovery.skills,
                diagnostics: &discovery.diagnostics,
            },
            limits: &Limits::default(),
            max_tool_result_bytes: None,
            authorities: &SymlinkAuthorities::default(),
        },
        SkillRequest {
            name: "review",
            location: Some(discovery.skills[0].path()),
            resource: None,
            offset: 0,
        },
    ))
    .expect("confined explicit skill loads cleanly");
    assert!(matches!(loaded, SkillExecution::Loaded(_)));
    assert!(loaded.model_output().contains("Checklist."));
}

#[test]
fn explicit_roots_report_malformed_relative_and_missing_cases() {
    let files = MemoryFileSystem::new()
        .with_file(
            "/host-skills/broken/SKILL.md",
            "---\nname: broken\ndescription: \"unterminated\n---\n\nBody.\n",
        )
        .with_file(
            "/host-skills/good/SKILL.md",
            "---\nname: good\ndescription: Valid skill\n---\n\nBody.\n",
        );

    let discovery = block_on(load_explicit_skill_roots(
        SkillHost::new(&files, Some(&files)),
        &[
            explicit_root("relative/skills"),
            explicit_root("/missing-root"),
            explicit_root("/host-skills"),
        ],
    ));

    assert_eq!(discovery.skills.len(), 1);
    assert_eq!(discovery.skills[0].name().as_str(), "good");
    assert_eq!(discovery.diagnostics.len(), 2);
    assert_eq!(discovery.diagnostics[0].scope, SkillDiagnosticScope::Root);
    assert_eq!(discovery.diagnostics[0].cause, SkillDiagnosticCause::Unreadable);
    assert_eq!(discovery.diagnostics[1].scope, SkillDiagnosticScope::Candidate);
    assert_eq!(
        discovery.diagnostics[1].cause,
        SkillDiagnosticCause::InvalidMetadata(InvalidMetadataCause::MalformedQuote)
    );
}

#[test]
fn explicit_roots_refuse_symlinked_root_and_escaped_candidates_while_preserving_legacy_managed_root() {
    let files = MemoryFileSystem::new()
        .with_file(
            "/outside/secret/SKILL.md",
            "---\nname: secret\ndescription: Outside\n---\n\nSecret.\n",
        )
        .with_file(
            "/host-skills/real/SKILL.md",
            "---\nname: real\ndescription: Real skill\n---\n\nReal.\n",
        )
        .with_link("/host-skills/linked", "/outside/secret")
        .with_link("/linked-root", "/outside");

    let explicit_no_links = block_on(load_explicit_skill_roots(
        SkillHost::new(&files, Some(&files)),
        &[explicit_root("/linked-root"), explicit_root("/host-skills")],
    ));
    assert_eq!(explicit_no_links.skills.len(), 1);
    assert_eq!(explicit_no_links.skills[0].name().as_str(), "real");
    assert_eq!(explicit_no_links.diagnostics.len(), 1);
    assert_eq!(explicit_no_links.diagnostics[0].path, PathBuf::from("/linked-root"));
    assert_eq!(explicit_no_links.diagnostics[0].scope, SkillDiagnosticScope::Root);
    assert_eq!(explicit_no_links.diagnostics[0].cause, SkillDiagnosticCause::Unreadable);

    let explicit_with_authority = block_on(load_explicit_skill_roots(
        SkillHost::new(&files, Some(&files)),
        &[SkillRoot {
            path: PathBuf::from("/host-skills"),
            source: SkillSource::WorkspaceShared,
            read_authority: Some(PathBuf::from("/host-skills")),
        }],
    ));
    assert_eq!(explicit_with_authority.skills.len(), 1);
    assert_eq!(explicit_with_authority.skills[0].name().as_str(), "real");
    assert_eq!(explicit_with_authority.diagnostics.len(), 1);
    assert_eq!(
        explicit_with_authority.diagnostics[0].cause,
        SkillDiagnosticCause::LinkedCandidateUnavailable
    );

    let confined_symlink_inner = MemoryFileSystem::new()
        .with_file(
            "/outside/secret/SKILL.md",
            "---\nname: secret\ndescription: Outside\n---\n\nSecret.\n",
        )
        .with_link("/confined/linked-root", "/outside");
    let confined_symlink_files = ConfinedFiles {
        allowed_root: PathBuf::from("/confined/linked-root"),
        inner: confined_symlink_inner.clone(),
    };
    let confined_symlink_discovery = block_on(load_explicit_skill_roots(
        SkillHost::new(&confined_symlink_files, Some(&confined_symlink_inner)),
        &[explicit_root("/confined/linked-root")],
    ));
    assert!(confined_symlink_discovery.skills.is_empty());
    assert_eq!(confined_symlink_discovery.diagnostics.len(), 1);
    assert_eq!(
        confined_symlink_discovery.diagnostics[0].scope,
        SkillDiagnosticScope::Root
    );
    assert_eq!(
        confined_symlink_discovery.diagnostics[0].cause,
        SkillDiagnosticCause::Unreadable
    );

    let legacy_managed_symlink = block_on(load_visible_skills(
        SkillHost::new(&files, Some(&files)),
        None,
        None,
        Path::new("/linked-root"),
        &RootPolicy {
            workspace_roots: &[],
            managed_root_source: Some(SkillSource::GlobalTrogonai),
            global_roots: &[],
        },
    ));
    assert!(legacy_managed_symlink.skills.is_empty());
    assert_eq!(legacy_managed_symlink.diagnostics.len(), 1);
    assert_eq!(legacy_managed_symlink.diagnostics[0].scope, SkillDiagnosticScope::Root);
    assert_eq!(
        legacy_managed_symlink.diagnostics[0].cause,
        SkillDiagnosticCause::Unreadable
    );
}
