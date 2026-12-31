//! Public command diagnostics returned by the Wasm host.

use std::convert::Infallible;
use trogon_decider_wasm_runtime::{GuestCommandDiagnostic, WasmCommandError};

#[test]
fn displays_as_code_colon_message() {
    let detail = GuestCommandDiagnostic {
        code: "already-registered".to_string(),
        message: "schedule already exists".to_string(),
        details: Vec::new(),
    };
    assert_eq!(detail.to_string(), "already-registered: schedule already exists");
}

#[test]
fn the_command_error_classifies_the_diagnostic_and_retains_its_causes() {
    let error = WasmCommandError::<Infallible, Infallible, Infallible>::Faulted(GuestCommandDiagnostic {
        code: "encode-failed".to_string(),
        message: "cannot encode event".to_string(),
        details: vec![("cause.0".to_string(), "invalid payload".to_string())],
    });
    assert_eq!(error.to_string(), "command faulted: encode-failed: cannot encode event");
    assert!(std::error::Error::source(&error).is_none());
    assert!(matches!(error, WasmCommandError::Faulted(diagnostic) if diagnostic.details[0].1 == "invalid payload"));
}

#[test]
fn converts_from_wit_command_diagnostic() {
    let wit_diagnostic = trogon_decider_wit::host::CommandDiagnostic {
        code: "code".to_string(),
        diagnostic: trogon_decider_wit::host::ErrorDetails {
            message: "message".to_string(),
            details: vec![("cause".to_string(), "inner failure".to_string())],
        },
    };
    let detail = GuestCommandDiagnostic::from(wit_diagnostic);
    assert_eq!(detail.code, "code");
    assert_eq!(detail.message, "message");
    assert_eq!(detail.details, vec![("cause".to_string(), "inner failure".to_string())]);
}
