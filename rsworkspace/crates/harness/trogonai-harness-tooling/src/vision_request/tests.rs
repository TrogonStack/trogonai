use super::*;

#[test]
fn reads_an_id_request() {
    let request = parse_vision_request(r#"{"image_ids":[1,3],"focus":"read the error"}"#).expect("well formed");
    assert_eq!(request.image_ids(), Some(&[1, 3][..]));
    assert_eq!(request.paths(), None);
    assert_eq!(request.focus, "read the error");
}

#[test]
fn reads_a_path_request() {
    let request = parse_vision_request(r#"{"paths":["/tmp/a.png"],"focus":"what is shown"}"#).expect("well formed");
    assert_eq!(request.paths(), Some(&["/tmp/a.png".to_owned()][..]));
    assert_eq!(request.image_ids(), None);
}

#[test]
fn refuses_naming_both_sources_or_neither() {
    assert_eq!(
        parse_vision_request(r#"{"image_ids":[1],"paths":["/a"],"focus":"x"}"#),
        Err(VisionRequestError::InvalidVisionRequest)
    );
    assert_eq!(
        parse_vision_request(r#"{"focus":"x"}"#),
        Err(VisionRequestError::InvalidVisionRequest)
    );
}

#[test]
fn refuses_an_extra_key() {
    assert_eq!(
        parse_vision_request(r#"{"image_ids":[1],"focus":"x","extra":1}"#),
        Err(VisionRequestError::InvalidVisionRequest)
    );
}

#[test]
fn refuses_arguments_that_are_not_a_json_object() {
    assert_eq!(
        parse_vision_request("not json"),
        Err(VisionRequestError::InvalidVisionJson)
    );
    assert_eq!(
        parse_vision_request("[1]"),
        Err(VisionRequestError::InvalidVisionRequest)
    );
}

#[test]
fn refuses_ids_that_are_not_catalog_ids() {
    assert_eq!(
        parse_vision_request(r#"{"image_ids":[],"focus":"x"}"#),
        Err(VisionRequestError::EmptyImageIds)
    );
    assert_eq!(
        parse_vision_request(r#"{"image_ids":[0],"focus":"x"}"#),
        Err(VisionRequestError::InvalidImageId)
    );
    assert_eq!(
        parse_vision_request(r#"{"image_ids":[-1],"focus":"x"}"#),
        Err(VisionRequestError::InvalidImageId)
    );
    assert_eq!(
        parse_vision_request(r#"{"image_ids":["1"],"focus":"x"}"#),
        Err(VisionRequestError::InvalidImageId)
    );
    assert_eq!(
        parse_vision_request(r#"{"image_ids":[2,2],"focus":"x"}"#),
        Err(VisionRequestError::DuplicateImageId)
    );
}

#[test]
fn refuses_paths_that_are_not_paths() {
    assert_eq!(
        parse_vision_request(r#"{"paths":[],"focus":"x"}"#),
        Err(VisionRequestError::EmptyPaths)
    );
    assert_eq!(
        parse_vision_request(r#"{"paths":["  "],"focus":"x"}"#),
        Err(VisionRequestError::InvalidImagePath)
    );
    assert_eq!(
        parse_vision_request(r#"{"paths":[7],"focus":"x"}"#),
        Err(VisionRequestError::InvalidImagePath)
    );
    assert_eq!(
        parse_vision_request(r#"{"paths":["/a","/a"],"focus":"x"}"#),
        Err(VisionRequestError::DuplicateImagePath)
    );

    let long = "/".repeat(MAX_PATH_BYTES + 1);
    let json = serde_json::json!({ "paths": [long], "focus": "x" }).to_string();
    assert_eq!(parse_vision_request(&json), Err(VisionRequestError::InvalidImagePath));
}

#[test]
fn refuses_a_focus_that_says_nothing_or_too_much() {
    assert_eq!(
        parse_vision_request(r#"{"image_ids":[1],"focus":" \t "}"#),
        Err(VisionRequestError::EmptyFocus)
    );
    assert_eq!(
        parse_vision_request(r#"{"image_ids":[1],"focus":7}"#),
        Err(VisionRequestError::InvalidVisionRequest)
    );

    let long = "f".repeat(MAX_FOCUS_BYTES + 1);
    let json = serde_json::json!({ "image_ids": [1], "focus": long }).to_string();
    assert_eq!(parse_vision_request(&json), Err(VisionRequestError::FocusTooLong));
}

#[test]
fn accepts_a_focus_of_exactly_the_limit() {
    let focus = "f".repeat(MAX_FOCUS_BYTES);
    let json = serde_json::json!({ "image_ids": [1], "focus": focus }).to_string();
    assert!(parse_vision_request(&json).is_ok());
}
