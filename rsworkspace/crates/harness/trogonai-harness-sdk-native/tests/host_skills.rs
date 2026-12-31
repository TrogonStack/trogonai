//! Integration tests for descriptor-scoped local skill directory loading.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use trogonai_harness_sdk::skills::SkillLimits;
use trogonai_harness_sdk_native::{LocalHost, LocalSkills, SkillDirectoryDiagnosticCause, SkillDirectoryError};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let base = std::env::temp_dir().canonicalize().expect("canonical temp dir");
        let path = base.join(format!(
            "trogonai-sdk-native-skills-{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir(&path).expect("create temp dir");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn local_skills_refuses_relative_missing_non_directory_and_symlinked_roots() {
    let dir = TempDir::new("roots");
    let regular = dir.0.join("not-a-dir.txt");
    std::fs::write(&regular, "plain file").unwrap();

    assert!(matches!(
        LocalSkills::load_directory("relative/skills", SkillLimits::default()),
        Err(SkillDirectoryError::RootNotAbsolute(_))
    ));
    assert!(matches!(
        LocalSkills::load_directory(dir.0.join("missing"), SkillLimits::default()),
        Err(SkillDirectoryError::RootMissing(_))
    ));
    assert!(matches!(
        LocalSkills::load_directory(&regular, SkillLimits::default()),
        Err(SkillDirectoryError::RootNotDirectory(_))
    ));

    #[cfg(unix)]
    {
        let target = dir.0.join("real-target");
        let nested_skills = target.join("skills");
        std::fs::create_dir_all(nested_skills.join("alpha")).unwrap();
        std::fs::write(
            nested_skills.join("alpha/SKILL.md"),
            "---\nname: alpha\ndescription: Ordinary canonical root skill\n---\n\nAlpha body.\n",
        )
        .unwrap();

        // Ordinary canonical absolute root (with and without trailing slash) loads cleanly.
        let loaded =
            LocalSkills::load_directory(&nested_skills, SkillLimits::default()).expect("canonical absolute root loads");
        assert!(loaded.diagnostics().is_empty());
        assert_eq!(loaded.catalog().len(), 1);
        assert!(loaded.catalog().get("alpha").is_some());

        let with_trailing_slash = PathBuf::from(format!("{}/", nested_skills.display()));
        let loaded_trailing = LocalSkills::load_directory(&with_trailing_slash, SkillLimits::default())
            .expect("canonical absolute root with trailing slash loads");
        assert!(loaded_trailing.diagnostics().is_empty());
        assert_eq!(loaded_trailing.catalog().len(), 1);

        // Final-component symlink, trailing slash on a symlink, and `/.` after a symlink are refused.
        let symlink_root = dir.0.join("linked-root");
        std::os::unix::fs::symlink(&nested_skills, &symlink_root).unwrap();
        assert!(matches!(
            LocalSkills::load_directory(&symlink_root, SkillLimits::default()),
            Err(SkillDirectoryError::RootSymlink(_))
        ));

        let symlink_trailing = PathBuf::from(format!("{}/", symlink_root.display()));
        assert!(matches!(
            LocalSkills::load_directory(&symlink_trailing, SkillLimits::default()),
            Err(SkillDirectoryError::RootSymlink(_))
        ));

        let symlink_dot = PathBuf::from(format!("{}/.", symlink_root.display()));
        assert!(matches!(
            LocalSkills::load_directory(&symlink_dot, SkillLimits::default()),
            Err(SkillDirectoryError::RootSymlink(_))
        ));

        // Symlinked ancestor in the middle of an absolute root is refused.
        let symlink_ancestor = dir.0.join("linked-ancestor");
        std::os::unix::fs::symlink(&target, &symlink_ancestor).unwrap();
        assert!(matches!(
            LocalSkills::load_directory(symlink_ancestor.join("skills"), SkillLimits::default()),
            Err(SkillDirectoryError::RootSymlink(_))
        ));

        // Parent-directory (`..`) components in root paths are refused conservatively.
        let parent_traversal = nested_skills.join("alpha").join("..");
        assert!(matches!(
            LocalSkills::load_directory(&parent_traversal, SkillLimits::default()),
            Err(SkillDirectoryError::RootUnreadable { .. })
        ));
    }
}

#[test]
fn local_skills_loads_valid_directory_and_reports_malformed_oversized_and_symlinked_entries() {
    let root = TempDir::new("entries");
    let outside = TempDir::new("outside");
    std::fs::write(outside.0.join("secret.txt"), "OUTSIDE_SECRET_DO_NOT_READ").unwrap();
    let outside_skill = outside.0.join("escaped-skill");
    std::fs::create_dir(&outside_skill).unwrap();
    std::fs::write(
        outside_skill.join("SKILL.md"),
        "---\nname: escaped\ndescription: Outside\n---\n\nOUTSIDE_SECRET_SKILL\n",
    )
    .unwrap();

    let audit = root.0.join("audit");
    std::fs::create_dir_all(audit.join("references")).unwrap();
    std::fs::write(
        audit.join("SKILL.md"),
        "---\nname: audit\ndescription: Audit host workflow\n---\n\nVerify every step.\n",
    )
    .unwrap();
    std::fs::write(audit.join("references/rules.md"), "rule-1: check bounds\n").unwrap();

    let malformed = root.0.join("malformed");
    std::fs::create_dir(&malformed).unwrap();
    std::fs::write(
        malformed.join("SKILL.md"),
        "---\nname: malformed\ndescription: \"unterminated\n---\n\nBroken.\n",
    )
    .unwrap();

    let oversized = root.0.join("oversized");
    std::fs::create_dir(&oversized).unwrap();
    std::fs::write(
        oversized.join("SKILL.md"),
        format!("---\nname: oversized\ndescription: Big\n---\n\n{}\n", "x".repeat(512)),
    )
    .unwrap();

    let non_skill_dir = root.0.join("empty-dir");
    std::fs::create_dir(&non_skill_dir).unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside_skill, root.0.join("linked-candidate")).unwrap();
        std::os::unix::fs::symlink(outside.0.join("secret.txt"), audit.join("references/linked-secret.md")).unwrap();
    }

    let limits = SkillLimits {
        max_file_bytes: 256,
        ..SkillLimits::default()
    };
    let loaded = LocalSkills::load_directory(&root.0, limits).expect("directory loads with diagnostics");
    let catalog = loaded.catalog();
    assert_eq!(catalog.len(), 1);
    let skill = catalog.get("audit").expect("valid audit skill admitted");
    assert_eq!(skill.description(), "Audit host workflow");
    assert!(skill.body().contains("Verify every step."));
    assert_eq!(
        skill.resources().get("references/rules.md").map(String::as_str),
        Some("rule-1: check bounds\n")
    );
    assert!(!skill.resources().contains_key("references/linked-secret.md"));
    assert!(catalog.get("malformed").is_none());
    assert!(catalog.get("oversized").is_none());
    assert!(catalog.get("escaped").is_none());

    assert!(loaded.diagnostics().iter().any(|diag| matches!(
        diag.cause,
        SkillDirectoryDiagnosticCause::InvalidMetadata("malformed_quote")
    )));
    assert!(
        loaded
            .diagnostics()
            .iter()
            .any(|diag| matches!(diag.cause, SkillDirectoryDiagnosticCause::Oversized))
    );
    #[cfg(unix)]
    {
        let symlink_refusals = loaded
            .diagnostics()
            .iter()
            .filter(|diag| matches!(diag.cause, SkillDirectoryDiagnosticCause::SymlinkRefused))
            .count();
        assert_eq!(symlink_refusals, 2);
    }

    assert!(matches!(
        loaded.into_strict_catalog(),
        Err(SkillDirectoryError::Diagnostics(_))
    ));
}

#[test]
fn local_host_profiles_keep_skills_opt_out_by_default_and_preserve_attached_catalog() {
    let workspace = TempDir::new("workspace");
    let skills_dir = TempDir::new("skills");
    let review = skills_dir.0.join("review");
    std::fs::create_dir(&review).unwrap();
    std::fs::write(
        review.join("SKILL.md"),
        "---\nname: review\ndescription: Host review\n---\n\nReview carefully.\n",
    )
    .unwrap();

    let default_profile = LocalHost::read_only(&workspace.0).unwrap().profile().unwrap();
    assert!(default_profile.skills().is_none());

    let catalog = LocalSkills::load_directory_strict(&skills_dir.0, SkillLimits::default()).unwrap();
    assert_eq!(catalog.len(), 1);
    let opted_in_profile = LocalHost::read_only(&workspace.0)
        .unwrap()
        .with_skills(catalog.clone())
        .profile()
        .unwrap();
    assert_eq!(opted_in_profile.skills(), Some(&catalog));

    let state = TempDir::new("state");
    let durable_profile = LocalHost::durable_read_only(&workspace.0, &state.0)
        .unwrap()
        .with_skills(catalog.clone())
        .profile()
        .unwrap();
    assert_eq!(durable_profile.skills(), Some(&catalog));
}
