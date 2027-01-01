use super::*;

#[test]
fn validated_values_enforce_bounds() -> Result<(), Box<dyn std::error::Error>> {
    assert!(DeviceElementReference::new("e-1").is_ok());
    assert!(DeviceElementReference::new(" ").is_err());
    assert!(DeviceElementReference::new("x".repeat(DeviceElementReference::MAX_LEN + 1)).is_err());
    assert!(DeviceModel::new("iPhone").is_ok());
    assert!(DeviceModel::new("x".repeat(DeviceModel::MAX_LEN + 1)).is_err());
    assert!(DeviceRuntime::new("17.0").is_ok());
    assert!(DeviceRuntime::new("x".repeat(DeviceRuntime::MAX_LEN + 1)).is_err());
    assert!(DeviceAppIdentifier::new("com.example.app").is_ok());
    assert!(DeviceAppIdentifier::new("bad id").is_err());
    assert!(DeviceAppSource::new("artifact://app").is_ok());
    assert!(DeviceAppSource::new("x".repeat(DeviceAppSource::MAX_LEN + 1)).is_err());
    assert!(DeviceTypedText::new("hello").is_ok());
    assert!(DeviceTypedText::new("x".repeat(DeviceTypedText::MAX_BYTES + 1)).is_err());
    assert!(DeviceAccessibilityText::new("hello").is_ok());
    assert!(DeviceAccessibilityText::new("x".repeat(DeviceAccessibilityText::MAX_BYTES + 1)).is_err());
    assert!(DeviceScreenshot::new("aGVsbG8=").is_ok());
    assert_eq!(DeviceScreenshot::new(""), Err(DeviceScreenshotError::Empty));
    assert!(DeviceScreenshot::new("not base64").is_err());
    let full_groups = DeviceScreenshot::MAX_BYTES / 3;
    assert_eq!(DeviceScreenshot::MAX_BYTES % 3, 2);
    assert!(DeviceScreenshot::new(format!("{}AAA=", "AAAA".repeat(full_groups))).is_ok());
    for too_large in ["AAAA".repeat(full_groups + 1), "AAAA".repeat(full_groups + 2)] {
        assert_eq!(
            DeviceScreenshot::new(too_large),
            Err(DeviceScreenshotError::TooLarge {
                max: DeviceScreenshot::MAX_BYTES
            })
        );
    }
    assert!(DeviceUrl::new("https://example.com").is_ok());
    assert!(DeviceUrl::new("not a url").is_err());
    assert!(DeviceSequence::new(DeviceSequence::MAX).is_ok());
    assert!(DeviceSequence::new(DeviceSequence::MAX + 1).is_err());
    assert!(DevicePoint::new(0, DevicePoint::MAX_COORDINATE).is_ok());
    assert!(DevicePoint::new(DevicePoint::MAX_COORDINATE + 1, 0).is_err());
    assert!(DeviceDuration::new(DeviceDuration::MIN_MILLIS).is_ok());
    assert!(DeviceDuration::new(DeviceDuration::MAX_MILLIS + 1).is_err());
    assert!(DeviceScreenSize::new(1, DeviceScreenSize::MAX_PIXELS).is_ok());
    assert!(DeviceScreenSize::new(0, 100).is_err());
    let origin = DevicePoint::new(0, 0)?;
    let next = DevicePoint::new(1, 1)?;
    assert!(DeviceSwipePath::new(vec![origin]).is_err());
    assert!(DeviceSwipePath::new(vec![origin, next]).is_ok());
    Ok(())
}

#[test]
fn bounds_apply_to_deserialized_values() {
    for rejected in [r#"{"x":100001,"y":0}"#, r#"{"x":0,"y":100001}"#] {
        assert!(serde_json::from_str::<DevicePoint>(rejected).is_err(), "{rejected}");
    }
    for rejected in [r#"{"width":0,"height":100}"#, r#"{"width":100,"height":100001}"#] {
        assert!(
            serde_json::from_str::<DeviceScreenSize>(rejected).is_err(),
            "{rejected}"
        );
    }
    assert!(serde_json::from_str::<DeviceSwipePath>(r#"[{"x":1,"y":1}]"#).is_err());
    assert!(serde_json::from_str::<DeviceSequence>("9007199254740992").is_err());
    assert!(serde_json::from_str::<DeviceDuration>("0").is_err());
    assert!(serde_json::from_str::<DeviceScreenshot>(r#""""#).is_err());
}

#[test]
fn an_operation_is_sequenced_exactly_when_it_changes_the_device() -> Result<(), Box<dyn std::error::Error>> {
    let sequence = DeviceSequence::new(7)?;
    let point = DevicePoint::new(1, 2)?;
    let app_id = DeviceAppIdentifier::new("com.example.app")?;
    let changing = [
        DeviceOp::Tap {
            target: DeviceTapTarget::Point { point },
            sequence,
        },
        DeviceOp::Swipe {
            path: DeviceSwipePath::new(vec![point, point])?,
            duration: DeviceDuration::new(DeviceDuration::MIN_MILLIS)?,
            sequence,
        },
        DeviceOp::TypeText {
            text: DeviceTypedText::new("hello")?,
            sequence,
        },
        DeviceOp::PressButton {
            button: DeviceButton::Home,
            sequence,
        },
        DeviceOp::OpenUrl {
            url: DeviceUrl::new("https://example.com")?,
            sequence,
        },
        DeviceOp::InstallApp {
            source: DeviceAppSource::new("artifact://app")?,
            sequence,
        },
        DeviceOp::LaunchApp {
            app_id: app_id.clone(),
            sequence,
        },
        DeviceOp::TerminateApp { app_id, sequence },
        DeviceOp::StartRecording { sequence },
        DeviceOp::StopRecording { sequence },
    ];
    for op in changing {
        assert!(op.changes_device(), "{op:?}");
        assert_eq!(op.sequence(), Some(sequence), "{op:?}");
    }
    for op in [
        DeviceOp::Describe,
        DeviceOp::Snapshot,
        DeviceOp::Screenshot,
        DeviceOp::TakeControl,
        DeviceOp::ReleaseControl,
    ] {
        assert!(!op.changes_device(), "{op:?}");
        assert_eq!(op.sequence(), None, "{op:?}");
    }
    Ok(())
}

#[test]
fn sensitive_debug_output_is_redacted() -> Result<(), Box<dyn std::error::Error>> {
    let typed = DeviceTypedText::new("secret typed text")?;
    let accessibility = DeviceAccessibilityText::new("secret accessibility text")?;
    let screenshot = DeviceScreenshot::new("c2Vuc2l0aXZl")?;
    for (debug, secret) in [
        (format!("{typed:?}"), "secret typed text"),
        (format!("{accessibility:?}"), "secret accessibility text"),
        (format!("{screenshot:?}"), "c2Vuc2l0aXZl"),
    ] {
        assert!(!debug.contains(secret), "{debug}");
        assert!(debug.contains("REDACTED"), "{debug}");
    }
    Ok(())
}
