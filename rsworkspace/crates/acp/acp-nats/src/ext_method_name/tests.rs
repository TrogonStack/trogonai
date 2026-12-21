use super::*;

#[test]
fn ext_method_name_valid() {
    assert!(ExtMethodName::new("my_custom_method").is_ok());
    assert!(ExtMethodName::new("simple").is_ok());
    assert!(ExtMethodName::new("method123").is_ok());
}

#[test]
fn ext_method_name_too_long_returns_err() {
    // The limit is on the stored name, so the `_` takes one of the 128 bytes.
    assert!(ExtMethodName::new("a".repeat(127)).is_ok());
    let err = ExtMethodName::new("a".repeat(128)).err().unwrap();
    assert_eq!(err, ExtMethodNameError::TooLong(129));
}

#[test]
fn ext_method_name_dotted_namespaces_accepted() {
    assert!(ExtMethodName::new("my.custom.method").is_ok());
    assert!(ExtMethodName::new("a.b").is_ok());
    assert!(ExtMethodName::new("vendor.operation").is_ok());
}

#[test]
fn ext_method_name_malformed_dots_rejected() {
    assert!(ExtMethodName::new("..method").is_err());
    assert!(ExtMethodName::new("method..name").is_err());
    assert!(ExtMethodName::new(".method").is_err());
    assert!(ExtMethodName::new("method.").is_err());
    assert!(ExtMethodName::new(".").is_err());
    assert!(ExtMethodName::new("_.method").is_err());
}

#[test]
fn ext_method_name_empty_returns_err() {
    let err = ExtMethodName::new("").err().unwrap();
    assert_eq!(err, ExtMethodNameError::Empty);
    assert_eq!(ExtMethodName::new("_").err().unwrap(), ExtMethodNameError::Empty);
}

#[test]
fn ext_method_name_wildcard_returns_err() {
    assert!(ExtMethodName::new("method.*").is_err());
    assert!(ExtMethodName::new("method.>").is_err());
}

#[test]
fn ext_method_name_whitespace_returns_err() {
    assert!(ExtMethodName::new("method name").is_err());
    assert!(ExtMethodName::new("method\t").is_err());
}

#[test]
fn ext_method_name_display_and_deref() {
    let name = ExtMethodName::new("my_method").unwrap();
    assert_eq!(format!("{}", name), "_my_method");
    assert_eq!(name.len(), 10);
    assert!(name.starts_with("_my"));
}

#[test]
fn ext_method_name_stores_one_form_whichever_way_it_arrives() {
    let bare = ExtMethodName::new("vendor/op").unwrap();
    let prefixed = ExtMethodName::new("_vendor/op").unwrap();
    assert_eq!(bare, prefixed);
    assert_eq!(bare.as_str(), "_vendor/op");
    assert_eq!(bare.protocol_method(), "_vendor/op");
}

#[test]
fn ext_method_name_error_display() {
    assert_eq!(format!("{}", ExtMethodNameError::Empty), "method must not be empty");
    assert_eq!(
        format!("{}", ExtMethodNameError::InvalidCharacter(' ')),
        "method contains invalid character: ' '"
    );
    assert_eq!(
        format!("{}", ExtMethodNameError::TooLong(200)),
        "method is too long: 200 bytes (max 128)"
    );
}

#[test]
fn ext_method_name_accepts_sdk_names() {
    assert_eq!(ExtMethodName::new("_vendor/method").unwrap().as_str(), "_vendor/method");
}

#[test]
fn ext_protocol_method_adds_the_underscore_only_when_missing() {
    assert_eq!(ext_protocol_method("_vendor/method"), "_vendor/method");
    assert_eq!(ext_protocol_method("vendor/method"), "_vendor/method");
    assert_eq!(ext_protocol_method("__double"), "__double");
}
