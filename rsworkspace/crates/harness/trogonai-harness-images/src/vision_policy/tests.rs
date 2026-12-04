use super::*;

#[test]
fn vision_policy_keeps_image_route_and_tool_visibility_coherent() {
    let cases = [
        (
            ImageInputSupport::Native,
            true,
            true,
            true,
            ImageRoute::Native,
            VisionToolMode::Unavailable,
        ),
        (
            ImageInputSupport::Native,
            false,
            false,
            false,
            ImageRoute::Native,
            VisionToolMode::Unavailable,
        ),
        (
            ImageInputSupport::NonNative,
            true,
            true,
            true,
            ImageRoute::Fallback,
            VisionToolMode::Required,
        ),
        (
            ImageInputSupport::NonNative,
            true,
            true,
            false,
            ImageRoute::Fallback,
            VisionToolMode::Optional,
        ),
        (
            ImageInputSupport::NonNative,
            false,
            true,
            true,
            ImageRoute::Unavailable,
            VisionToolMode::Unavailable,
        ),
        (
            ImageInputSupport::NonNative,
            true,
            false,
            false,
            ImageRoute::Unavailable,
            VisionToolMode::Unavailable,
        ),
        (
            ImageInputSupport::Unknown,
            true,
            true,
            true,
            ImageRoute::Unavailable,
            VisionToolMode::Unavailable,
        ),
    ];

    for (support, fallback, tool, pending, expected_route, expected_mode) in cases {
        let policy = vision_policy(support, fallback, tool, pending);
        assert_eq!(policy.route, expected_route);
        assert_eq!(policy.mode, expected_mode);
        assert_eq!(
            policy.route == ImageRoute::Fallback,
            policy.mode != VisionToolMode::Unavailable
        );
    }

    for support in [
        ImageInputSupport::Unknown,
        ImageInputSupport::NonNative,
        ImageInputSupport::Native,
    ] {
        for fallback_available in [false, true] {
            for tool_registered in [false, true] {
                for pending_images in [false, true] {
                    let policy = vision_policy(support, fallback_available, tool_registered, pending_images);
                    assert_eq!(
                        policy.route == ImageRoute::Fallback,
                        policy.mode != VisionToolMode::Unavailable
                    );
                    if support == ImageInputSupport::Native {
                        assert_eq!(policy.route, ImageRoute::Native);
                        assert_eq!(policy.mode, VisionToolMode::Unavailable);
                    }
                    if support == ImageInputSupport::Unknown {
                        assert_eq!(policy.route, ImageRoute::Unavailable);
                        assert_eq!(policy.mode, VisionToolMode::Unavailable);
                    }
                    if !fallback_available || !tool_registered {
                        assert!(policy.mode == VisionToolMode::Unavailable || support == ImageInputSupport::Native);
                    }
                }
            }
        }
    }
}
