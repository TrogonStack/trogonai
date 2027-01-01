use serde_json::json;

use super::*;

const OWNER: Owner<'static> = Owner {
    sandbox_id: "sbx-1",
    lease_id: "lease-1",
};

#[test]
fn the_lease_label_and_sandbox_id_must_match_before_reading_the_policy() {
    let record = json!({"id": "sbx-1", "labels": {"trogon.lease_id": "lease-1"}});
    assert_eq!(verify_owned(200, record.to_string().as_bytes(), &OWNER), Ok(()));
    assert_eq!(
        verify_owned(200, br#"{"id":"other"}"#, &OWNER),
        Err(Observation::IdentityMismatch)
    );
    assert_eq!(
        verify_owned(200, br#"{"id":"sbx-1","labels":{"trogon.lease_id":"other"}}"#, &OWNER),
        Err(Observation::LeaseLabelMismatch)
    );
}

#[test]
fn only_applied_rules_count_and_their_values_stay_private() {
    let policy = json!({
        "desired": {"block_all": false},
        "desired_revision": 3,
        "applied_revision": 3,
        "applied": {"block_all": true, "allow_cidrs": ["10.0.0.0/8"]}
    });
    let observed = parse_policy(200, policy.to_string().as_bytes());
    assert_eq!(
        observed,
        Observation::OwnedNativePresent {
            block_all: Field::BooleanTrue,
            allow_cidrs: Field::ArrayStrings,
            allow_domains: Field::Missing,
        }
    );
    assert!(!format!("{observed:?}").contains("10.0.0.0"));
}

#[test]
fn every_value_shape_has_a_name() {
    let cases = [
        (None, Field::Missing),
        (Some(json!(null)), Field::Null),
        (Some(json!("")), Field::StringEmpty),
        (Some(json!([])), Field::ArrayEmpty),
        (Some(json!(["a"])), Field::ArrayStrings),
        (Some(json!(["a", 1])), Field::ArrayMixed),
        (Some(json!(3)), Field::Number),
        (Some(json!({})), Field::Object),
        (Some(json!(false)), Field::BooleanFalse),
    ];
    for (value, shape) in cases {
        assert_eq!(Field::of(value.as_ref()), shape);
    }
}

#[test]
fn statuses_and_bodies_that_cannot_be_read_are_named() {
    assert_eq!(verify_owned(404, b"", &OWNER), Err(Observation::NativeAbsent));
    assert_eq!(parse_policy(500, b""), Observation::UnexpectedHttpStatus);
    assert_eq!(parse_policy(200, b"not json"), Observation::JsonMalformed);
    assert_eq!(
        parse_policy(200, &vec![b' '; MAX_BODY_BYTES + 1]),
        Observation::BodyTooLarge
    );
    assert_eq!(parse_policy(200, b"{}"), Observation::ReconciliationRequired);
}

#[test]
fn a_report_is_complete_only_with_a_blocked_restricted_lease_and_no_strays() {
    let open = parse_policy(200, br#"{"desired_revision":1,"applied":null}"#);
    let blocked = parse_policy(
        200,
        br#"{"desired_revision":1,"applied_revision":1,"applied":{"block_all":true,"allow_cidrs":[]}}"#,
    );
    let report = Report {
        allow_all_control: open,
        deny_all_restricted: blocked,
        unexpected_grant_count: 0,
    };
    assert!(report.complete());
    for applied in [
        json!({"block_all": true,"allow_cidrs":["10.0.0.0/8"]}),
        json!({"block_all": true,"allow_cidrs":[],"allow_domains":["example.org"]}),
        json!(null),
    ] {
        let policy = json!({"desired_revision":1, "applied_revision":1, "applied":applied});
        let restricted = parse_policy(200, policy.to_string().as_bytes());
        assert!(
            !Report {
                deny_all_restricted: restricted,
                ..report
            }
            .complete()
        );
    }
    assert!(
        !Report {
            unexpected_grant_count: 1,
            ..report
        }
        .complete()
    );
}
