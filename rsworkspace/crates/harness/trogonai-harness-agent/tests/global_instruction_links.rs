//! Global instruction links use the home authority without widening project rules.

#![allow(clippy::expect_used)]

use std::path::Path;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_agent::context_contract::{ContextTurnId, InitialContextInput, OmissionReason};
use trogonai_harness_agent::project_context::{
    DefaultContextProvider, InstructionScopeMetadata, StructuredProviderContext,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_host::{MapEnvironment, Tracer};
use trogonai_harness_permissions::command_effect::TargetOs;

const HOME: &str = "/home/dev";
const GLOBAL: &str = "/home/dev/.trogonai-agent/AGENTS.md";
const PROJECT: &str = "/home/dev/work/AGENTS.md";

fn gather(files: MemoryFileSystem, home: &str) -> StructuredProviderContext {
    let provider = DefaultContextProvider::new(
        Arc::new(memory_host(files.with_directory("/home/dev/work"))),
        Arc::new(MapEnvironment::new()),
        Arc::new(Tracer::disabled()),
        TargetOs::Linux,
        Some(home.to_owned()),
    );
    block_on(provider.gather_structured(&InitialContextInput {
        turn: ContextTurnId::scoped("global-instruction-links", 1),
        workspace_root: Path::new("/home/dev/work"),
        access_scope: None,
        targets: &[],
        omissions: &[],
        omission_summary: None,
        context_limits: &trogonai_harness_config::Limits::default(),
        bounded_reconstruction: false,
    }))
}

#[test]
fn global_links_elsewhere_in_home_keep_logical_provenance_and_project_boundaries() {
    let shared = "/home/dev/dotfiles/instructions.md";
    let gathered = gather(
        MemoryFileSystem::new()
            .with_file(shared, "SHARED_GLOBAL_RULE\n")
            .with_link(GLOBAL, shared)
            .with_link(PROJECT, shared),
        HOME,
    );

    let text = gathered.context.content.as_deref().expect("global rules");
    assert!(
        text.contains(&format!(
            "<global-rules from=\"{GLOBAL}\">\nSHARED_GLOBAL_RULE\n</global-rules>"
        )),
        "{text}"
    );
    assert_eq!(text.matches("SHARED_GLOBAL_RULE").count(), 1);
    assert_eq!(gathered.context.delivered_sources, [GLOBAL]);
    assert_eq!(gathered.included.len(), 1);
    assert_eq!(gathered.included[0].source, GLOBAL);
    assert_eq!(gathered.included[0].scope, InstructionScopeMetadata::Global);
    assert!(
        gathered
            .omissions
            .iter()
            .any(|omission| { omission.source == PROJECT && omission.reason == OmissionReason::Symlink })
    );
    assert!(!text.contains(shared), "canonical target leaked into provenance");
}

#[test]
fn global_links_cannot_escape_home_or_use_a_sibling_with_the_same_prefix() {
    for target in ["/outside/instructions.md", "/home/developer/instructions.md"] {
        let gathered = gather(
            MemoryFileSystem::new()
                .with_file(target, "OUTSIDE_GLOBAL_RULE\n")
                .with_link(GLOBAL, target),
            HOME,
        );

        let text = gathered.context.content.as_deref().expect("omission");
        assert!(!text.contains("OUTSIDE_GLOBAL_RULE"), "{text}");
        assert!(gathered.context.delivered_sources.is_empty());
        assert!(gathered.included.is_empty());
        assert!(
            gathered
                .omissions
                .iter()
                .any(|omission| { omission.source == GLOBAL && omission.reason == OmissionReason::Symlink })
        );
    }
}

#[test]
fn relative_global_links_can_reach_dotfiles_within_home() {
    let gathered = gather(
        MemoryFileSystem::new()
            .with_file("/home/dev/dotfiles/instructions.md", "RELATIVE_GLOBAL_RULE\n")
            .with_link(GLOBAL, "../dotfiles/instructions.md"),
        HOME,
    );
    assert!(
        gathered
            .context
            .content
            .as_deref()
            .expect("relative global rule")
            .contains("RELATIVE_GLOBAL_RULE")
    );
    assert_eq!(gathered.context.delivered_sources, [GLOBAL]);
}

#[test]
fn global_links_use_the_canonical_home_and_final_target() {
    let target = "/home/dev/dotfiles/instructions.md";
    let gathered = gather(
        MemoryFileSystem::new()
            .with_file(target, "CANONICAL_HOME_RULE\n")
            .with_link("/home/alias", HOME)
            .with_link(GLOBAL, "/home/dev/dotfiles/next.md")
            .with_link("/home/dev/dotfiles/next.md", target),
        "/home/alias",
    );
    assert!(
        gathered
            .context
            .content
            .as_deref()
            .expect("canonical home rule")
            .contains("CANONICAL_HOME_RULE")
    );
    assert_eq!(gathered.context.delivered_sources, [GLOBAL]);

    let escaped = gather(
        MemoryFileSystem::new()
            .with_file("/outside/instructions.md", "ESCAPED_CHAIN_RULE\n")
            .with_link(GLOBAL, "/home/dev/dotfiles/next.md")
            .with_link("/home/dev/dotfiles/next.md", "/outside/instructions.md"),
        HOME,
    );
    assert!(escaped.context.delivered_sources.is_empty());
    assert!(
        escaped
            .omissions
            .iter()
            .any(|omission| { omission.source == GLOBAL && omission.reason == OmissionReason::Symlink })
    );
}
