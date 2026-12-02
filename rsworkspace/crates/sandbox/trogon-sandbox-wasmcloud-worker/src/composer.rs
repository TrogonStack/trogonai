use wac_graph::types::Package;
use wac_graph::{CompositionGraph, EncodeOptions, NodeId};
use wasmparser::{Parser, Payload, Validator, WasmFeatures};

use crate::constants::{CAPTURE_INTERFACE, HANDLER_INTERFACE, RUN_INTERFACE, STDERR_INTERFACE, STDOUT_INTERFACE};
use crate::interface_name::InterfaceName;
use crate::{CappedGuest, ComposeError, ComposedComponent, RunnerArtifacts};

/// The stdio component's filtered environment export, which every guest environment import is wired
/// to so the guest never reads the run token.
const ENVIRONMENT_INTERFACE: &str = "wasi:cli/environment@0.3.0";

/// Composes the capped guest, the stdio capture component and the runner into one component.
///
/// The graph is acyclic, which is why capture is a separate instance: the guest writes to stdio's
/// `stdout`/`stderr`, and the runner calls the guest's `run`, then stdio's `capture`.
///
/// ```text
/// stdio  <- guest   (wasi:cli/stdout, wasi:cli/stderr, wasi:cli/environment)
/// guest  <- runner  (wasi:cli/run)
/// stdio  <- runner  (capture)
/// runner exports wasi:http/handler
/// ```
///
/// The guest never sees the host's `wasi:cli/environment`: stdio re-exports it without
/// `TROGON_RUN_TOKEN`, and every `wasi:cli/environment` import the guest has, at any version, is wired
/// to that filtered export. A version whose shape does not fit fails the composition instead of
/// falling through to the host. Guest-side interfaces are wired only when the guest imports them.
///
/// Every other import is hoisted to the composed component, so the host satisfies it. The result is
/// validated, must export the handler, and must import only WASI interfaces.
#[derive(Debug, Clone)]
pub struct Composer {
    artifacts: RunnerArtifacts,
}

impl Composer {
    pub fn new(artifacts: RunnerArtifacts) -> Self {
        Self { artifacts }
    }

    /// Composes `guest` with the runner artifacts. CPU bound: call from a blocking context.
    pub fn compose(&self, guest: &CappedGuest) -> Result<ComposedComponent, ComposeError> {
        let mut graph = CompositionGraph::new();
        let stdio_pkg = register(&mut graph, "stdio", "local:stdio-capture", self.artifacts.stdio())?;
        let guest_pkg = register(&mut graph, "guest", "local:guest", guest.bytes())?;
        let runner_pkg = register(&mut graph, "runner", "local:runner", self.artifacts.runner())?;

        let stdio = graph.instantiate(stdio_pkg);
        let guest_instance = graph.instantiate(guest_pkg);
        let runner = graph.instantiate(runner_pkg);

        for import in guest_imports(guest.bytes())? {
            let Some(export) = stdio_export_for(&import) else {
                continue;
            };
            let argument = alias(&mut graph, stdio, export)?;
            graph.set_instantiation_argument(guest_instance, &import, argument)?;
        }
        let capture = alias(&mut graph, stdio, CAPTURE_INTERFACE)?;
        let run = alias(&mut graph, guest_instance, RUN_INTERFACE)?;
        graph.set_instantiation_argument(runner, RUN_INTERFACE, run)?;
        graph.set_instantiation_argument(runner, CAPTURE_INTERFACE, capture)?;
        let handler = alias(&mut graph, runner, HANDLER_INTERFACE)?;
        graph.export(handler, HANDLER_INTERFACE)?;

        let bytes = graph.encode(EncodeOptions::default())?;
        validate(&bytes)?;
        Ok(ComposedComponent { bytes })
    }
}

fn register(
    graph: &mut CompositionGraph,
    role: &'static str,
    name: &str,
    bytes: &[u8],
) -> Result<wac_graph::PackageId, ComposeError> {
    let package = Package::from_bytes(name, None, bytes.to_vec(), graph.types_mut())
        .map_err(|source| ComposeError::Package { role, source })?;
    Ok(graph.register_package(package)?)
}

/// The guest's top-level import names.
fn guest_imports(bytes: &[u8]) -> Result<Vec<String>, ComposeError> {
    let mut depth = 0usize;
    let mut names = Vec::new();
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.map_err(ComposeError::Invalid)? {
            Payload::Version { .. } => depth += 1,
            Payload::End(_) => depth = depth.saturating_sub(1),
            Payload::ComponentImportSection(section) if depth == 1 => {
                for import in section {
                    names.push(import.map_err(ComposeError::Invalid)?.name.name.to_string());
                }
            }
            _ => {}
        }
    }
    Ok(names)
}

/// The stdio export that satisfies a guest import, or `None` when the import is hoisted to the host.
fn stdio_export_for(import: &str) -> Option<&'static str> {
    if import == STDOUT_INTERFACE {
        return Some(STDOUT_INTERFACE);
    }
    if import == STDERR_INTERFACE {
        return Some(STDERR_INTERFACE);
    }
    let name = InterfaceName::parse(import)?;
    let is_environment = name.namespace == "wasi" && name.package == "cli" && name.interface == "environment";
    is_environment.then_some(ENVIRONMENT_INTERFACE)
}

fn alias(graph: &mut CompositionGraph, instance: NodeId, name: &str) -> Result<NodeId, ComposeError> {
    Ok(graph.alias_instance_export(instance, name)?)
}

fn validate(bytes: &[u8]) -> Result<(), ComposeError> {
    Validator::new_with_features(WasmFeatures::all())
        .validate_all(bytes)
        .map_err(ComposeError::Invalid)?;
    let mut depth = 0usize;
    let mut exports_handler = false;
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.map_err(ComposeError::Invalid)? {
            Payload::Version { .. } => depth += 1,
            Payload::End(_) => depth = depth.saturating_sub(1),
            Payload::ComponentImportSection(section) if depth == 1 => {
                for import in section {
                    let name = import.map_err(ComposeError::Invalid)?.name.name;
                    if InterfaceName::parse(name).is_none_or(|n| n.namespace != "wasi") {
                        return Err(ComposeError::ForeignImport(name.to_string()));
                    }
                }
            }
            Payload::ComponentExportSection(section) if depth == 1 => {
                for export in section {
                    if export.map_err(ComposeError::Invalid)?.name.name == HANDLER_INTERFACE {
                        exports_handler = true;
                    }
                }
            }
            _ => {}
        }
    }
    if exports_handler {
        Ok(())
    } else {
        Err(ComposeError::MissingHandler)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn component(wat_text: &str) -> Vec<u8> {
        wat::parse_str(wat_text).expect("valid wat")
    }

    #[test]
    fn validation_requires_the_handler_export() {
        let bytes = component("(component)");
        assert!(matches!(validate(&bytes), Err(ComposeError::MissingHandler)));
    }

    #[test]
    fn validation_refuses_a_non_wasi_import() {
        let bytes = component(r#"(component (import "acme:evil/thing@0.1.0" (instance)))"#);
        assert!(matches!(validate(&bytes), Err(ComposeError::ForeignImport(name)) if name.starts_with("acme:")));
    }

    #[test]
    fn validation_refuses_garbage() {
        assert!(matches!(validate(b"nope"), Err(ComposeError::Invalid(_))));
    }

    #[test]
    fn every_environment_version_is_served_by_stdio() {
        for import in [
            "wasi:cli/environment@0.3.0",
            "wasi:cli/environment@0.3.1",
            "wasi:cli/environment@0.3.0-rc-2026-01-06",
            "wasi:cli/environment",
        ] {
            assert_eq!(stdio_export_for(import), Some(ENVIRONMENT_INTERFACE), "{import}");
        }
    }

    #[test]
    fn stdout_and_stderr_are_served_by_stdio_and_the_rest_is_hoisted() {
        assert_eq!(stdio_export_for(STDOUT_INTERFACE), Some(STDOUT_INTERFACE));
        assert_eq!(stdio_export_for(STDERR_INTERFACE), Some(STDERR_INTERFACE));
        for import in [
            "wasi:clocks/monotonic-clock@0.3.0",
            "wasi:cli/stdin@0.3.0",
            "acme:cli/environment@0.3.0",
            "wasi:other/environment@0.3.0",
        ] {
            assert_eq!(stdio_export_for(import), None, "{import}");
        }
    }

    #[test]
    fn reads_only_the_top_level_imports() {
        let bytes = component(
            r#"(component
                (import "wasi:cli/environment@0.3.0" (instance))
                (component (import "wasi:cli/stdout@0.3.0" (instance)))
            )"#,
        );
        assert_eq!(
            guest_imports(&bytes).expect("parses"),
            vec!["wasi:cli/environment@0.3.0".to_string()]
        );
    }

    #[test]
    fn a_component_that_is_not_a_component_names_its_role() {
        let guest = CappedGuest {
            bytes: component("(component)"),
            memories_seen: 0,
            memories_capped: 0,
            budget_pages: 1,
        };
        let composer = Composer::new(RunnerArtifacts::new(b"junk".to_vec(), b"junk".to_vec()));
        assert!(matches!(
            composer.compose(&guest),
            Err(ComposeError::Package { role: "stdio", .. })
        ));
    }
}
