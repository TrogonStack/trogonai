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
mod tests;
