use super::*;

#[test]
fn image_preparation_failures_use_the_upload_notice() {
    let failure = vision_path_preparation_failure(VisionPathCaptureError::ImagePreparationFailed)
        .expect("semantic failures become bodies");

    assert_eq!(failure.status_detail, "ImagePreparationFailed");
    assert!(
        failure
            .model_output
            .contains("Vision could not prepare an approved image path.")
    );
    assert!(failure.model_output.contains(IMAGE_PREPARATION_FAILED_NOTICE));
}

#[test]
fn too_large_paths_keep_the_size_guidance() {
    let failure = vision_path_preparation_failure(VisionPathCaptureError::ImageTooLarge)
        .expect("semantic failures become bodies");

    assert_eq!(failure.status_detail, "ImageTooLarge");
    assert!(failure.model_output.contains("20 MiB"));
}

#[test]
fn operational_errors_propagate() {
    assert!(vision_path_preparation_failure(VisionPathCaptureError::Cancelled).is_err());
    assert!(vision_path_preparation_failure(VisionPathCaptureError::TimedOut).is_err());
}
