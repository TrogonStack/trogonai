//! Public command diagnostics returned by the Wasm host.

use trogon_decider_wasm_runtime::GuestCommandError;

#[test]
fn displays_as_code_colon_message() {
    let detail = GuestCommandError {
        code: "already-registered".to_string(),
        message: "schedule already exists".to_string(),
        details: Vec::new(),
    };
    assert_eq!(detail.to_string(), "already-registered: schedule already exists");
}

#[test]
fn implements_error_trait_without_source() {
    let detail = GuestCommandError {
        code: "code".to_string(),
        message: "message".to_string(),
        details: Vec::new(),
    };
    assert!(std::error::Error::source(&detail).is_none());
}

#[test]
fn converts_from_wit_command_error() {
    let wit_error = trogon_decider_wit::host::CommandError {
        code: "code".to_string(),
        diagnostic: trogon_decider_wit::host::ErrorDetails {
            message: "message".to_string(),
            details: vec![("cause".to_string(), "inner failure".to_string())],
        },
    };
    let detail = GuestCommandError::from(wit_error);
    assert_eq!(detail.code, "code");
    assert_eq!(detail.message, "message");
    assert_eq!(detail.details, vec![("cause".to_string(), "inner failure".to_string())]);
}
