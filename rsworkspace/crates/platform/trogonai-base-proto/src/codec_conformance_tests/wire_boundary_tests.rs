use crate::google::r#type::{DateTime, TimeZone};
use crate::test_support::{assert_embedded_validation, assert_field_wire_types};
use crate::trogon::error::v1alpha1::{FieldOptions, MessageOptions, message_options};

#[test]
fn error_template_fields_enforce_their_wire_types_and_validate_nested_options() {
    assert_field_wire_types::<MessageOptions>(&[1], &[]);
    assert_embedded_validation::<MessageOptions>(&[1]);
    assert_field_wire_types::<message_options::Template>(&[1, 2, 3, 6, 7], &[4, 5]);
    assert_embedded_validation::<message_options::Template>(&[6, 7]);
    assert_field_wire_types::<message_options::HelpLink>(&[1, 2], &[]);
    assert_field_wire_types::<message_options::MetadataEntry>(&[1, 2], &[3]);
    assert_field_wire_types::<FieldOptions>(&[2, 3], &[1]);
    assert_field_wire_types::<crate::r#gen::elixirpb::FileOptions>(&[1], &[]);
}

#[test]
fn datetime_fields_validate_scalars_and_both_nested_offset_alternatives() {
    assert_field_wire_types::<DateTime>(&[8, 9], &[1, 2, 3, 4, 5, 6, 7]);
    assert_embedded_validation::<DateTime>(&[8, 9]);
    assert_field_wire_types::<TimeZone>(&[1, 2], &[]);
}

#[test]
fn content_fields_reject_wrong_types_and_truncation_during_decoding() {
    assert_field_wire_types::<crate::trogon::content::v1alpha1::Content>(&[1, 2], &[]);
}

mod rpc_tests;

mod transport_tests;
