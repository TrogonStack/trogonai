use crate::test_support::assert_field_wire_types;
use crate::trogon::nats::micro::v1alpha1::{MethodOptions, ServiceOptions};
use crate::trogonai::grpc_nats_micro::v1::{FailRequest, FailResponse, SayRequest, SayResponse};

#[test]
fn transport_fields_reject_wrong_types_and_truncation_during_decoding() {
    assert_field_wire_types::<SayRequest>(&[1], &[]);
    assert_field_wire_types::<SayResponse>(&[1], &[]);
    assert_field_wire_types::<FailRequest>(&[2], &[1]);
    assert_field_wire_types::<FailResponse>(&[1], &[]);
    assert_field_wire_types::<ServiceOptions>(&[3, 4, 5], &[6]);
    assert_field_wire_types::<MethodOptions>(&[3], &[]);
}
