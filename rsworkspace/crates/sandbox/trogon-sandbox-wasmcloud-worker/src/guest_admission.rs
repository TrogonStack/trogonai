use wasmparser::{Encoding, Parser, Payload};

use crate::GuestAdmissionError;
use crate::constants::RUN_INTERFACE;
use crate::interface_name::InterfaceName;

/// A guest component that passed admission: it exports `wasi:cli/run@0.3.0` and imports only
/// allowlisted WASI 0.3.x interfaces.
///
/// The allowlist is `wasi:cli/{environment,stdin,stdout,stderr,exit,types,terminal-*}`,
/// `wasi:clocks/*` and `wasi:random/*`, all at 0.3.x. `wasi:http` is refused because egress is
/// deny-only, so a grant would be useless. `wasi:filesystem`, `wasi:sockets`, any other WASI package,
/// any non-WASI import and any 0.2.x guest are refused with their own error.
#[derive(Debug, Clone)]
pub struct GuestAdmission {
    bytes: Vec<u8>,
}

impl GuestAdmission {
    /// Parses `bytes` and admits them or says why not.
    pub fn admit(bytes: Vec<u8>) -> Result<Self, GuestAdmissionError> {
        let mut depth = 0usize;
        let mut exports_run = false;
        let mut saw_header = false;
        for payload in Parser::new(0).parse_all(&bytes) {
            match payload? {
                Payload::Version { encoding, .. } => {
                    if !saw_header && encoding == Encoding::Module {
                        return Err(GuestAdmissionError::NotAComponent);
                    }
                    saw_header = true;
                    depth += 1;
                }
                Payload::StartSection { .. } => return Err(GuestAdmissionError::CoreStart),
                Payload::End(_) => depth = depth.saturating_sub(1),
                Payload::ComponentImportSection(section) if depth == 1 => {
                    for import in section {
                        check_import(import?.name.name)?;
                    }
                }
                Payload::ComponentExportSection(section) if depth == 1 => {
                    for export in section {
                        if export?.name.name == RUN_INTERFACE {
                            exports_run = true;
                        }
                    }
                }
                _ => {}
            }
        }
        if !exports_run {
            return Err(GuestAdmissionError::MissingRun);
        }
        Ok(Self { bytes })
    }

    /// The admitted component bytes.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

fn check_import(name: &str) -> Result<(), GuestAdmissionError> {
    let Some(parsed) = InterfaceName::parse(name) else {
        return Err(GuestAdmissionError::NonWasi(name.to_string()));
    };
    if parsed.namespace != "wasi" {
        return Err(GuestAdmissionError::NonWasi(name.to_string()));
    }
    match parsed.major_minor() {
        Some(("0", "3")) => {}
        Some(("0", "2")) => return Err(GuestAdmissionError::PreviewTwo(name.to_string())),
        _ => return Err(GuestAdmissionError::UnsupportedVersion(name.to_string())),
    }
    match parsed.package {
        "cli" if cli_interface_allowed(parsed.interface) => Ok(()),
        "clocks" | "random" => Ok(()),
        "http" => Err(GuestAdmissionError::Http(name.to_string())),
        "filesystem" => Err(GuestAdmissionError::Filesystem(name.to_string())),
        "sockets" => Err(GuestAdmissionError::Sockets(name.to_string())),
        _ => Err(GuestAdmissionError::UnlistedWasi(name.to_string())),
    }
}

fn cli_interface_allowed(interface: &str) -> bool {
    matches!(
        interface,
        "environment" | "stdin" | "stdout" | "stderr" | "exit" | "types"
    ) || interface.starts_with("terminal-")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a component that imports `imports` (as instances) and exports `exports` (as instances
    /// re-exported from component-level instance imports), from WAT.
    fn component(imports: &[&str], exports: &[&str]) -> Vec<u8> {
        let mut wat = String::from("(component\n");
        for (i, name) in imports.iter().enumerate() {
            wat.push_str(&format!("  (import \"{name}\" (instance $i{i}))\n"));
        }
        for (i, name) in exports.iter().enumerate() {
            wat.push_str(&format!("  (instance $e{i})\n  (export \"{name}\" (instance $e{i}))\n"));
        }
        wat.push_str(")\n");
        wat::parse_str(wat).expect("valid wat")
    }

    fn run_only(imports: &[&str]) -> Vec<u8> {
        component(imports, &["wasi:cli/run@0.3.0"])
    }

    #[test]
    fn refuses_core_start_sections() {
        let bytes = wat::parse_str(
            r#"(component
            (core module $m (func $start) (start $start))
            (core instance (instantiate $m))
            (instance $e)
            (export "wasi:cli/run@0.3.0" (instance $e))
        )"#,
        )
        .expect("wat");
        assert!(GuestAdmission::admit(bytes).is_err());
    }

    #[test]
    fn admits_an_allowlisted_guest() {
        let bytes = run_only(&[
            "wasi:cli/environment@0.3.0",
            "wasi:cli/stdout@0.3.0",
            "wasi:cli/stderr@0.3.0",
            "wasi:cli/stdin@0.3.0",
            "wasi:cli/exit@0.3.0",
            "wasi:cli/types@0.3.0",
            "wasi:cli/terminal-stdout@0.3.0",
            "wasi:clocks/monotonic-clock@0.3.0",
            "wasi:clocks/wall-clock@0.3.1",
            "wasi:random/random@0.3.0",
        ]);
        let guest = GuestAdmission::admit(bytes.clone()).expect("admitted");
        assert_eq!(guest.bytes(), bytes.as_slice());
    }

    #[test]
    fn hello_fixture_passes_and_the_composed_bulk_fixture_has_no_core_start() {
        GuestAdmission::admit(include_bytes!("../tests/fixtures/hello-guest.wasm").to_vec())
            .expect("the hello fixture is admitted");
        let bulk = include_bytes!("../tests/fixtures/composed-bulk.wasm");
        for payload in Parser::new(0).parse_all(bulk) {
            assert!(!matches!(
                payload.expect("the bulk fixture parses"),
                Payload::StartSection { .. }
            ));
        }
        // The bulk probe is already composed and needs HTTP to test the host's egress policy.
        assert!(matches!(
            GuestAdmission::admit(bulk.to_vec()),
            Err(GuestAdmissionError::Http(_))
        ));
    }

    #[test]
    fn admits_a_guest_with_no_imports() {
        GuestAdmission::admit(run_only(&[])).expect("admitted");
    }

    #[test]
    fn refuses_a_core_module() {
        let bytes = wat::parse_str("(module)").expect("wat");
        assert!(matches!(
            GuestAdmission::admit(bytes),
            Err(GuestAdmissionError::NotAComponent)
        ));
    }

    #[test]
    fn refuses_garbage() {
        assert!(matches!(
            GuestAdmission::admit(b"not wasm".to_vec()),
            Err(GuestAdmissionError::Unreadable(_))
        ));
    }

    #[test]
    fn refuses_a_component_without_run() {
        let bytes = component(&["wasi:cli/stdout@0.3.0"], &[]);
        assert!(matches!(
            GuestAdmission::admit(bytes),
            Err(GuestAdmissionError::MissingRun)
        ));
    }

    #[test]
    fn refuses_a_run_export_at_another_version() {
        let bytes = component(&[], &["wasi:cli/run@0.2.0"]);
        assert!(matches!(
            GuestAdmission::admit(bytes),
            Err(GuestAdmissionError::MissingRun)
        ));
    }

    #[test]
    fn refuses_a_preview_two_guest() {
        let bytes = run_only(&["wasi:cli/stdout@0.2.3"]);
        assert!(matches!(
            GuestAdmission::admit(bytes),
            Err(GuestAdmissionError::PreviewTwo(_))
        ));
    }

    #[test]
    fn refuses_an_unknown_wasi_version() {
        let bytes = run_only(&["wasi:cli/stdout@1.0.0"]);
        assert!(matches!(
            GuestAdmission::admit(bytes),
            Err(GuestAdmissionError::UnsupportedVersion(_))
        ));
        let bytes = run_only(&["wasi:cli/stdout"]);
        assert!(matches!(
            GuestAdmission::admit(bytes),
            Err(GuestAdmissionError::UnsupportedVersion(_))
        ));
    }

    #[test]
    fn refuses_wasi_http() {
        for name in ["wasi:http/client@0.3.0", "wasi:http/types@0.3.0"] {
            assert!(matches!(
                GuestAdmission::admit(run_only(&[name])),
                Err(GuestAdmissionError::Http(_))
            ));
        }
    }

    #[test]
    fn refuses_wasi_filesystem() {
        let bytes = run_only(&["wasi:filesystem/preopens@0.3.0"]);
        assert!(matches!(
            GuestAdmission::admit(bytes),
            Err(GuestAdmissionError::Filesystem(_))
        ));
    }

    #[test]
    fn refuses_wasi_sockets() {
        let bytes = run_only(&["wasi:sockets/tcp@0.3.0"]);
        assert!(matches!(
            GuestAdmission::admit(bytes),
            Err(GuestAdmissionError::Sockets(_))
        ));
    }

    #[test]
    fn refuses_an_unlisted_cli_interface() {
        let bytes = run_only(&["wasi:cli/run@0.3.0"]);
        assert!(matches!(
            GuestAdmission::admit(bytes),
            Err(GuestAdmissionError::UnlistedWasi(_))
        ));
    }

    #[test]
    fn refuses_an_unlisted_wasi_package() {
        let bytes = run_only(&["wasi:keyvalue/store@0.3.0"]);
        assert!(matches!(
            GuestAdmission::admit(bytes),
            Err(GuestAdmissionError::UnlistedWasi(_))
        ));
    }

    #[test]
    fn refuses_a_non_wasi_import() {
        let bytes = run_only(&["acme:thing/api@0.1.0"]);
        assert!(matches!(
            GuestAdmission::admit(bytes),
            Err(GuestAdmissionError::NonWasi(_))
        ));
    }
}
