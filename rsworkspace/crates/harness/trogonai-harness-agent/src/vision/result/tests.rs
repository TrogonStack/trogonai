use super::*;
use serde_json::json;

fn ok_result(image_id: usize) -> VisionImageResult {
    VisionImageResult {
        image_id,
        outcome: ImageOutcome::Ok(ImageEvidence {
            summary: "verified image evidence".to_owned(),
            visible_text: Vec::new(),
            details: Vec::new(),
        }),
    }
}

#[test]
fn the_schema_pins_the_batch_size_in_both_directions() {
    let schema = build_provider_response_schema(3).expect("a legal batch");
    let images = &schema["properties"]["images"];
    assert_eq!(images["minItems"], 3);
    assert_eq!(images["maxItems"], 3);
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(
        images["items"]["anyOf"][1]["properties"]["error"]["enum"][0],
        "vision_unavailable"
    );
}

#[test]
fn the_schema_refuses_a_batch_it_cannot_describe() {
    assert_eq!(build_provider_response_schema(0), Err(VisionSchemaError));
    assert_eq!(
        build_provider_response_schema(MAX_PROVIDER_IMAGES_PER_BATCH + 1),
        Err(VisionSchemaError)
    );
    assert!(build_provider_response_schema(MAX_PROVIDER_IMAGES_PER_BATCH).is_ok());
}

#[test]
fn reads_a_well_formed_provider_answer() {
    let json = r#"{"images":[{"image_id":2,"status":"ok","summary":"a chart","visible_text":["Q3"],"details":[]}]}"#;
    let result = parse_vision_provider_result(json, 1024).expect("well formed");
    assert_eq!(
        result.images,
        vec![VisionImageResult {
            image_id: 2,
            outcome: ImageOutcome::Ok(ImageEvidence {
                summary: "a chart".to_owned(),
                visible_text: vec!["Q3".to_owned()],
                details: Vec::new(),
            }),
        }]
    );
}

#[test]
fn reads_an_answer_through_one_json_fence() {
    let json = "```json\n{\"images\":[{\"image_id\":1,\"status\":\"failed\",\"error\":\"vision_unavailable\"}]}\n```";
    let result = parse_vision_provider_result(json, 1024).expect("well formed");
    assert_eq!(
        result.images[0].outcome,
        ImageOutcome::Failed(VisionFailure::VisionUnavailable)
    );
}

#[test]
fn a_fence_without_a_newline_is_not_a_fence() {
    let json = "```json{\"images\":[]}```";
    assert_eq!(
        parse_vision_provider_result(json, 1024),
        Err(VisionResultError::InvalidVisionJson)
    );
}

#[test]
fn refuses_an_answer_that_is_too_long_before_reading_it() {
    let json = r#"{"images":[{"image_id":1,"status":"ok","summary":"s","visible_text":[],"details":[]}]}"#;
    assert_eq!(
        parse_vision_provider_result(json, json.len() - 1),
        Err(VisionResultError::ProviderResultTooLarge)
    );
    assert!(parse_vision_provider_result(json, json.len()).is_ok());
}

#[test]
fn refuses_answers_that_are_not_vision_results() {
    for json in [
        r#"{"images":[]}"#,
        r#"{"images":{}}"#,
        r#"{"images":[],"extra":1}"#,
        r#"{"other":[]}"#,
        r#"{"images":[{"image_id":1,"status":"maybe"}]}"#,
        r#"{"images":[{"image_id":1,"status":"failed","error":"other"}]}"#,
        r#"{"images":[{"image_id":1,"status":"ok","summary":"s","visible_text":[],"details":[],"extra":1}]}"#,
        r#"{"images":[{"image_id":1,"status":"ok","summary":"  ","visible_text":[],"details":[]}]}"#,
        r#"{"images":[{"image_id":1,"status":"ok","summary":"s","visible_text":[7],"details":[]}]}"#,
    ] {
        assert_eq!(
            parse_vision_provider_result(json, 4096),
            Err(VisionResultError::InvalidVisionResult),
            "{json}"
        );
    }
}

#[test]
fn refuses_a_batch_larger_than_the_provider_may_answer() {
    let images: Vec<Value> = (1..=MAX_PROVIDER_IMAGES_PER_BATCH + 1)
        .map(|id| json!({ "image_id": id, "status": "failed", "error": "vision_unavailable" }))
        .collect();
    let json = json!({ "images": images }).to_string();
    assert_eq!(
        parse_vision_provider_result(&json, 8192),
        Err(VisionResultError::TooManyProviderImages)
    );
}

#[test]
fn refuses_a_repeated_or_impossible_image_id() {
    let repeated = r#"{"images":[{"image_id":1,"status":"failed","error":"vision_unavailable"},{"image_id":1,"status":"failed","error":"vision_unavailable"}]}"#;
    assert_eq!(
        parse_vision_provider_result(repeated, 4096),
        Err(VisionResultError::DuplicateImageId)
    );
    let zero = r#"{"images":[{"image_id":0,"status":"failed","error":"vision_unavailable"}]}"#;
    assert_eq!(
        parse_vision_provider_result(zero, 4096),
        Err(VisionResultError::InvalidImageId)
    );
}

#[test]
fn merging_answers_for_every_requested_id_in_order() {
    let merged = merge_vision_results(&[3, 1], &[ok_result(1)]).expect("well formed");
    assert_eq!(merged.images[0].image_id, 3);
    assert_eq!(
        merged.images[0].outcome,
        ImageOutcome::Failed(VisionFailure::MissingProviderRecord)
    );
    assert_eq!(merged.images[1], ok_result(1));
}

#[test]
fn merging_refuses_a_record_that_was_not_asked_for() {
    assert_eq!(
        merge_vision_results(&[1], &[ok_result(2)]),
        Err(VisionResultError::UnauthorizedImageId)
    );
    assert_eq!(merge_vision_results(&[], &[]), Err(VisionResultError::EmptyImageIds));
    assert_eq!(
        merge_vision_results(&[1, 1], &[]),
        Err(VisionResultError::DuplicateImageId)
    );
    assert_eq!(
        merge_vision_results(&[1, 2], &[ok_result(1), ok_result(1)]),
        Err(VisionResultError::DuplicateImageId)
    );
}

#[test]
fn serializes_evidence_in_the_documented_order() {
    let result = VisionResult {
        images: vec![VisionImageResult {
            image_id: 4,
            outcome: ImageOutcome::Ok(ImageEvidence {
                summary: "a \"chart\"".to_owned(),
                visible_text: vec!["Q3".to_owned()],
                details: vec!["blurry".to_owned()],
            }),
        }],
    };
    assert_eq!(
        stringify_vision_result(&result).expect("valid"),
        r#"{"images":[{"image_id":4,"status":"ok","summary":"a \"chart\"","visible_text":["Q3"],"details":["blurry"]}]}"#
    );
}

#[test]
fn serializes_a_failure_with_its_advice() {
    let result = VisionResult {
        images: vec![VisionImageResult {
            image_id: 1,
            outcome: ImageOutcome::Failed(VisionFailure::OutputLimitExceeded(OutputLimit {
                observed_bytes: 900,
                configured_bytes: 400,
            })),
        }],
    };
    assert_eq!(
        stringify_vision_result(&result).expect("valid"),
        concat!(
            r#"{"images":[{"image_id":1,"status":"failed","error":{"code":"output_limit_exceeded","#,
            r#""message":"Vision produced 900 bytes; the configured budget is 400 bytes.","#,
            r#""retryable":true,"suggestion":"Call Vision again with a narrower focus or fewer images."}}]}"#
        )
    );
}

#[test]
fn only_a_local_image_failure_is_not_worth_repeating() {
    assert!(!VisionFailure::ImageUnavailable.retryable());
    for failure in [
        VisionFailure::ProviderResponseInvalid,
        VisionFailure::VisionUnavailable,
        VisionFailure::MissingProviderRecord,
        VisionFailure::OutputLimitExceeded(OutputLimit {
            observed_bytes: 2,
            configured_bytes: 1,
        }),
    ] {
        assert!(failure.retryable(), "{failure:?}");
    }
}

#[test]
fn serializing_refuses_a_result_that_would_not_read_back() {
    let zero = VisionResult {
        images: vec![ok_result(0)],
    };
    assert_eq!(stringify_vision_result(&zero), Err(VisionResultError::InvalidImageId));

    let repeated = VisionResult {
        images: vec![ok_result(1), ok_result(1)],
    };
    assert_eq!(
        stringify_vision_result(&repeated),
        Err(VisionResultError::DuplicateImageId)
    );

    let unexceeded = VisionResult {
        images: vec![VisionImageResult {
            image_id: 1,
            outcome: ImageOutcome::Failed(VisionFailure::OutputLimitExceeded(OutputLimit {
                observed_bytes: 10,
                configured_bytes: 10,
            })),
        }],
    };
    assert_eq!(
        stringify_vision_result(&unexceeded),
        Err(VisionResultError::InvalidVisionResult)
    );
}

#[test]
fn an_empty_result_serializes_to_an_empty_list() {
    assert_eq!(
        stringify_vision_result(&VisionResult::default()).expect("valid"),
        r#"{"images":[]}"#
    );
}

#[test]
fn every_failure_code_has_a_distinct_wire_name() {
    let codes = [
        FailureCode::ImageUnavailable,
        FailureCode::ProviderResponseInvalid,
        FailureCode::OutputLimitExceeded,
        FailureCode::VisionUnavailable,
        FailureCode::MissingProviderRecord,
    ];
    let mut names: Vec<&str> = codes.iter().map(|code| code.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), codes.len());
}
