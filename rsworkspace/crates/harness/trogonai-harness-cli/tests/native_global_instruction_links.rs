//! Native instruction gathering retains home and project link boundaries.
#![allow(clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use futures_executor::block_on;
use std::os::unix::fs::symlink;
use trogonai_harness_agent::context_contract::{ContextTurnId, InitialContextInput, OmissionReason};
use trogonai_harness_agent::project_context::{DefaultContextProvider, InstructionScopeMetadata};
use trogonai_harness_host::memory::{FixedClock, OfflineTransport};
use trogonai_harness_host::{Capabilities, Host, MapEnvironment, NoSecretStore, NoUrlOpener, Tracer};
use trogonai_harness_host_native::fs::NativeFileSystem;
use trogonai_harness_permissions::command_effect::TargetOs;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).expect("clock").as_nanos();
        let root = std::env::temp_dir().join(format!(
            "trogonai-global-instruction-links-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir(&root).expect("fixture root");
        Self(root.canonicalize().expect("canonical fixture root"))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn native_global_instruction_links_follow_canonical_home_without_project_escape() {
    let tree = Fixture::new();
    let home = tree.0.join("home");
    let workspace = home.join("work");
    for directory in [home.join(".trogonai-agent"), home.join("dotfiles"), workspace.clone()] {
        std::fs::create_dir_all(directory).expect("fixture directory");
    }
    let target = home.join("dotfiles/instructions.md");
    std::fs::write(&target, "NATIVE_GLOBAL_RULE\n").expect("shared instruction");
    let global = home.join(".trogonai-agent/AGENTS.md");
    let project = workspace.join("AGENTS.md");
    symlink("../dotfiles/instructions.md", &global).expect("relative global link");
    symlink(&target, &project).expect("project escape link");
    let alias = tree.0.join("home-alias");
    symlink(&home, &alias).expect("home alias");

    let host = Host::builder(
        Capabilities::SANDBOXED,
        Arc::new(FixedClock::new()),
        Arc::new(NativeFileSystem),
        Arc::new(OfflineTransport),
        Arc::new(NoSecretStore),
        Arc::new(NoUrlOpener),
    )
    .build();
    let provider = DefaultContextProvider::new(
        Arc::new(host),
        Arc::new(MapEnvironment::new()),
        Arc::new(Tracer::disabled()),
        TargetOs::Linux,
        Some(alias.to_string_lossy().into_owned()),
    );
    let gather = || {
        block_on(provider.gather_structured(&InitialContextInput {
            turn: ContextTurnId::scoped("native-global-instruction-links", 1),
            workspace_root: Path::new(&workspace),
            access_scope: None,
            targets: &[],
            omissions: &[],
            omission_summary: None,
            context_limits: &trogonai_harness_config::Limits::default(),
            bounded_reconstruction: false,
        }))
    };
    let gathered = gather();
    let text = gathered.context.content.as_deref().expect("global rule");
    assert_eq!(text.matches("NATIVE_GLOBAL_RULE").count(), 1, "{text}");
    assert_eq!(gathered.context.delivered_sources, [global.to_string_lossy()]);
    assert_eq!(gathered.included.len(), 1);
    assert_eq!(gathered.included[0].scope, InstructionScopeMetadata::Global);
    assert!(gathered.omissions.iter().any(|omission| {
        omission.source == project.to_string_lossy() && omission.reason == OmissionReason::Symlink
    }));
    assert!(!text.contains(target.to_str().expect("fixture path")));

    let outside = tree.0.join("home-other/instructions.md");
    std::fs::create_dir_all(outside.parent().expect("outside parent")).expect("outside directory");
    std::fs::write(&outside, "OUTSIDE_NATIVE_RULE\n").expect("outside rule");
    std::fs::remove_file(&global).expect("remove global link");
    symlink(&outside, &global).expect("outside home link");
    let gathered = gather();
    assert!(gathered.context.delivered_sources.is_empty());
    assert!(
        gathered.omissions.iter().any(|omission| {
            omission.source == global.to_string_lossy() && omission.reason == OmissionReason::Symlink
        })
    );
    assert!(
        !gathered
            .context
            .content
            .as_deref()
            .unwrap_or_default()
            .contains("OUTSIDE_NATIVE_RULE")
    );
}
