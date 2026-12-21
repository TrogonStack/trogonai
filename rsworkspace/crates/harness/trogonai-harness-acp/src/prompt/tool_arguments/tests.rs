use super::*;

#[test]
fn validated_arguments_are_reserialized_canonically() {
    assert_eq!(
        Ok("{\"path\":\"README.md\"}".to_owned()),
        write_validated_tool_arguments(" { \"path\" : \"README.md\" } ")
    );
}

#[test]
fn malformed_arguments_are_refused() {
    assert_eq!(
        Err(InvalidToolArgumentsJsonError),
        write_validated_tool_arguments("{\"path\":}")
    );
}
