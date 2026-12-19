use super::*;

#[test]
fn round2_specific_rex_error_codes_precede_generic_matches() {
    for (name, code, reason) in [
        ("method_not_found", Code::UNIMPLEMENTED, "REX_METHOD_UNSUPPORTED"),
        ("session_not_found", Code::NOT_FOUND, "REX_NOT_FOUND"),
    ] {
        let fault = rex_fault(RexClientError::Rex {
            code: name.to_owned(),
            status: 404,
        });
        assert_eq!(fault.code().code(), code);
        let info = fault.status().details[0]
            .unpack_if::<ErrorInfo>(ErrorInfo::TYPE_URL)
            .expect("decode")
            .expect("ErrorInfo");
        assert_eq!(info.reason, reason);
        assert_eq!(info.metadata["rex_code"], name);
    }
}
