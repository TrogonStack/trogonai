use std::fs::File;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use rustix::fs::{Mode, OFlags, open};
use trogonai_harness_sdk::skills::SkillLimits;

use super::{LocalSkills, MAX_DIAGNOSTICS, SkillDirectoryDiagnosticCause, SkillDirectoryError};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let base = std::env::temp_dir().canonicalize().expect("canonical temp dir");
        let path = base.join(format!(
            "trogonai-sdk-native-skills-unit-{prefix}-{}-{}",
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
fn descriptor_scoped_enumeration_reads_opened_directory_after_path_swap() {
    let container = TempDir::new("fd-scope");
    let original = container.0.join("original");
    let swapped = container.0.join("swapped");
    std::fs::create_dir_all(original.join("pinned")).unwrap();
    std::fs::write(
        original.join("pinned/SKILL.md"),
        "---\nname: pinned\ndescription: From original fd\n---\n\nORIGINAL_FD_CONTENT\n",
    )
    .unwrap();

    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
    let opened = File::from(open(&original, flags, Mode::empty()).expect("open original root"));

    std::fs::rename(&original, &swapped).unwrap();
    std::fs::create_dir_all(original.join("impostor")).unwrap();
    std::fs::write(
        original.join("impostor/SKILL.md"),
        "---\nname: impostor\ndescription: Planted after open\n---\n\nIMPOSTOR_CONTENT\n",
    )
    .unwrap();

    let loaded = LocalSkills::load_open_root(&opened, &original, SkillLimits::default()).expect("descriptor load");
    assert!(loaded.diagnostics().is_empty());
    assert_eq!(loaded.catalog().len(), 1);
    let skill = loaded.catalog().get("pinned").expect("read from original descriptor");
    assert!(skill.body().contains("ORIGINAL_FD_CONTENT"));
    assert!(loaded.catalog().get("impostor").is_none());
}

#[test]
fn large_directory_traversal_and_diagnostics_are_bounded_including_rejected_entries() {
    let root = TempDir::new("bounded-large");
    for index in 0..90 {
        let bad = root.0.join(format!("bad-{index:03}"));
        std::fs::create_dir(&bad).unwrap();
        std::fs::write(
            bad.join("SKILL.md"),
            "---\nname: bad\ndescription: \"unterminated\n---\n\nBroken.\n",
        )
        .unwrap();
    }

    let tight = SkillLimits {
        max_skills: 2,
        max_resources_per_skill: 2,
        ..SkillLimits::default()
    };
    let loaded = LocalSkills::load_directory(&root.0, tight).expect("bounded load finishes cleanly");
    assert!(loaded.catalog().is_empty());
    assert!(
        loaded
            .diagnostics()
            .iter()
            .any(|diag| diag.cause == SkillDirectoryDiagnosticCause::LimitExceeded),
        "must record truncation when directory exceeds candidate scan bound"
    );
    assert!(loaded.diagnostics().len() <= MAX_DIAGNOSTICS);
    assert!(matches!(
        loaded.into_strict_catalog(),
        Err(SkillDirectoryError::Diagnostics(_))
    ));

    let wide_limits = SkillLimits {
        max_skills: 64,
        ..SkillLimits::default()
    };
    let wide = LocalSkills::load_directory(&root.0, wide_limits).expect("wide load stays diagnostic-bounded");
    assert_eq!(wide.diagnostics().len(), MAX_DIAGNOSTICS);
    assert!(wide.diagnostics_truncated());
    assert!(matches!(
        wide.into_strict_catalog(),
        Err(SkillDirectoryError::Diagnostics(_))
    ));
}

#[cfg(unix)]
#[test]
fn nonblocking_regular_file_open_rejects_fifo_without_blocking() {
    let root = TempDir::new("fifo");
    let candidate = root.0.join("fifo-skill");
    std::fs::create_dir(&candidate).unwrap();
    let fifo = candidate.join("SKILL.md");
    let status = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("mkfifo available on unix");
    assert!(status.success(), "mkfifo must create test fifo");

    let loaded = LocalSkills::load_directory(&root.0, SkillLimits::default()).expect("load must not block on fifo");
    assert!(loaded.catalog().is_empty());
    assert!(
        loaded
            .diagnostics()
            .iter()
            .any(|diag| diag.path == fifo && diag.cause == SkillDirectoryDiagnosticCause::Unreadable),
        "FIFO SKILL.md must be refused as unreadable without blocking"
    );
}
