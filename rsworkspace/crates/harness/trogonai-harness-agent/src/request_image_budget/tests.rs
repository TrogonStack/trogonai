use trogonai_harness_images::VerifiedSnapshot;
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::tool_image::ToolImage;
use trogonai_harness_types::{ToolCallId, ToolName, ToolStatus};

use super::*;

fn limits(max_request_bytes: usize, max_images: usize) -> RequestImageLimits {
    RequestImageLimits {
        max_request_bytes: RequestByteLimit::new(max_request_bytes),
        max_images,
    }
}

#[test]
fn oldest_images_leave_until_the_request_fits() {
    let limits = limits(1000, 10);
    let sizes = [400, 400, 400];
    assert_eq!(oldest_images_to_withhold(&sizes, 1000, limits), 0);
    assert_eq!(oldest_images_to_withhold(&sizes, 1001, limits), 1);
    assert_eq!(oldest_images_to_withhold(&sizes, 1300, limits), 3);
    assert_eq!(oldest_images_to_withhold(&sizes, 50_000, limits), 3);
    assert_eq!(oldest_images_to_withhold(&[], 50_000, limits), 0);
}

#[test]
fn oldest_images_leave_when_a_request_carries_too_many() {
    let limits = limits(1_000_000, 2);
    let sizes = [10, 10, 10, 10];
    assert_eq!(oldest_images_to_withhold(&sizes, 100, limits), 2);
    assert_eq!(oldest_images_to_withhold(&sizes[..2], 100, limits), 0);
}

fn attachment(id: usize) -> ImageAttachment {
    ImageAttachment {
        id,
        path: "shot.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }
}

fn tool_image(encoded_len: usize) -> ToolImage {
    ToolImage {
        data: "A".repeat(encoded_len),
        mime_type: "image/png".to_owned(),
    }
}

#[test]
fn withholding_keeps_history_and_names_how_to_reload_each_image() {
    let mut held = VerifiedAttachments::none();
    held.hold(
        attachment(1),
        VerifiedSnapshot::from_admitted(vec![0; 3000], "image/png"),
    );
    let messages = vec![
        Message::User {
            content: "compare these".to_owned(),
            images: vec![attachment(1)],
        },
        Message::tool_result(
            ToolCallId::new("a-call").expect("call id"),
            ToolName::new("read_file").expect("tool name"),
            "<path>a.png</path>",
            ToolStatus::Success,
        )
        .remembering(
            ToolResultMemory::inline(18, 18, false)
                .saving_images("image-result-call_a")
                .carrying(vec![tool_image(4000), tool_image(4000)]),
        ),
    ];

    let first =
        withhold_oldest_images(&messages, &held, 12_500, limits(9000, 100), 4096).expect("the attachment is enough");
    assert_eq!(first.withheld(), 1);
    let first = first.into_messages();
    let Message::User { content, images } = &first[0] else {
        panic!("the prompt stays a prompt");
    };
    assert!(images.is_empty());
    assert_eq!(
        content,
        "[Image #1 not sent to keep the request under the provider's size limit.]\ncompare these"
    );
    assert_eq!(first[1].memory().expect("memory").images().len(), 2);

    let second = withhold_oldest_images(&messages, &held, 12_500, limits(5000, 100), 4096).expect("every image leaves");
    assert_eq!(second.withheld(), 3);
    let second = second.into_messages();
    assert!(second[1].memory().expect("memory").images().is_empty());
    assert_eq!(
        second[1].content(),
        Some(
            "[2 images from this result not sent to keep the request under the provider's size limit. Use read_tool_result with handle image-result-call_a to load them again.]\n<path>a.png</path>"
        )
    );

    let Message::User { content, images } = &messages[0] else {
        panic!("the prompt stays a prompt");
    };
    assert_eq!(images.len(), 1);
    assert_eq!(content, "compare these");
    assert_eq!(messages[1].memory().expect("memory").images().len(), 2);

    assert_eq!(
        withhold_oldest_images(&messages, &held, 9000, limits(9000, 100), 4096),
        None
    );
}

#[test]
fn a_withheld_snapshot_attachment_points_at_its_saved_file() {
    let mut notice = String::new();
    write_attachment_notice(
        &mut notice,
        &ImageAttachment {
            snapshot_path: Some("/home/u/.trogonai-agent/sessions/s/images/3.bin".to_owned()),
            ..attachment(3)
        },
    );
    assert_eq!(
        notice,
        "[Image #3 not sent to keep the request under the provider's size limit. The original is saved at /home/u/.trogonai-agent/sessions/s/images/3.bin; read_file it to see it again.]\n"
    );
}

#[test]
fn a_withheld_tool_image_without_a_saved_handle_says_so_plainly() {
    assert_eq!(
        tool_images_notice(1, None),
        "[1 image from this result not sent to keep the request under the provider's size limit.]\n"
    );
    assert_eq!(
        tool_images_notice(1, Some("image-result-a")),
        "[1 image from this result not sent to keep the request under the provider's size limit. Use read_tool_result with handle image-result-a to load it again.]\n"
    );
}

#[test]
fn a_tool_note_stays_within_the_result_text_limit() {
    let messages = vec![
        Message::tool_result(
            ToolCallId::new("a-call").expect("call id"),
            ToolName::new("read_file").expect("tool name"),
            "évidence".repeat(40),
            ToolStatus::Success,
        )
        .remembering(ToolResultMemory::inline(1, 1, false).carrying(vec![tool_image(4000)])),
    ];
    let withheld = withhold_oldest_images(&messages, &VerifiedAttachments::none(), 9000, limits(5000, 100), 120)
        .expect("the image leaves")
        .into_messages();
    assert!(withheld[0].content().expect("content").len() <= 120);
    assert!(withheld[0].memory().expect("memory").was_truncated());
}

fn held_images(sizes: &[usize]) -> (Vec<Message>, VerifiedAttachments) {
    let mut held = VerifiedAttachments::none();
    let messages = sizes
        .iter()
        .enumerate()
        .map(|(index, raw)| {
            held.hold(
                attachment(index + 1),
                VerifiedSnapshot::from_admitted(vec![0; *raw], "image/png"),
            );
            Message::User {
                content: "look".to_owned(),
                images: vec![attachment(index + 1)],
            }
        })
        .collect();
    (messages, held)
}

#[test]
fn images_no_request_can_carry_leave_before_it_is_built() {
    let (messages, held) = held_images(&[3000; 6]);
    let limits = limits(RequestByteLimit::DEFAULT.bytes(), 100);
    assert!(withhold_images_past_limit(&messages, &held, limits, 4096).is_none());

    let (messages, held) = held_images(&[9_000_000; 6]);
    let withheld = withhold_images_past_limit(&messages, &held, limits, 4096)
        .expect("72,000,000 B of images cannot fit 31,457,280 B");
    assert_eq!(withheld.withheld(), 4);
}

#[test]
fn a_lowered_limit_does_not_lower_the_pre_pass_bound() {
    let (messages, held) = held_images(&[3000; 6]);
    let lowered = limits(10_000, 100);
    assert!(withhold_images_past_limit(&messages, &held, lowered, 4096).is_none());
}

#[test]
fn the_image_count_limit_applies_before_the_body_is_built() {
    let (messages, held) = held_images(&[30; 5]);
    let withheld =
        withhold_images_past_limit(&messages, &held, limits(1_000_000, 2), 4096).expect("five images exceed two");
    assert_eq!(withheld.withheld(), 3);
}

#[test]
fn the_pre_pass_never_withholds_an_image_the_exact_fit_would_keep() {
    let raw = [900, 1200, 300, 2400, 600, 1500];
    let (messages, held) = held_images(&raw);
    let sizes: Vec<usize> = raw.iter().map(|raw| encoded_len(*raw)).collect();
    let lower_bound: usize = sizes.iter().sum();
    for max_bytes in (0..=lower_bound + 2000).step_by(37) {
        for max_images in 1..=raw.len() {
            let limits = RequestImageLimits {
                max_request_bytes: RequestByteLimit::new(max_bytes),
                max_images,
            };
            let pre_pass =
                withhold_images_past_limit(&messages, &held, limits, 4096).map_or(0, |withheld| withheld.withheld());
            for overhead in [0, 1, 500, 4000] {
                let exact = oldest_images_to_withhold(&sizes, lower_bound + overhead, limits);
                assert!(
                    pre_pass <= exact,
                    "limit {max_bytes} images {max_images} overhead {overhead}: pre-pass {pre_pass} > exact {exact}"
                );
            }
        }
    }
}

#[test]
fn the_image_count_comes_from_the_vendor_the_request_is_headed_to() {
    let model = |slug: &str| ModelId::new(slug).expect("model");
    assert_eq!(
        RequestImageLimits::for_route(&ProviderId::Gateway, &model("anthropic/claude-haiku-4.5"), None),
        limits(RequestByteLimit::DEFAULT.bytes(), 100)
    );
    assert_eq!(
        RequestImageLimits::for_route(&ProviderId::Codex, &model("gpt-5.2"), None).max_images,
        1500
    );
    assert_eq!(
        RequestImageLimits::for_route(&ProviderId::Gateway, &model("rust/fixture1"), None).max_images,
        DEFAULT_MAX_REQUEST_IMAGES
    );
    assert_eq!(
        RequestImageLimits::for_route(
            &ProviderId::Gateway,
            &model("rust/fixture1"),
            Some(RequestByteLimit::new(4000))
        )
        .max_request_bytes,
        RequestByteLimit::new(4000)
    );
}

fn rejected(images_sent: usize) -> RejectedRequest {
    RejectedRequest {
        images_sent,
        serialized_bytes: Some(40_000),
        replay_safe: true,
        cancelled: false,
    }
}

fn too_large() -> ProviderError {
    ProviderError::Upstream {
        status: 413,
        message: "Payload Too Large".to_owned(),
    }
}

#[test]
fn size_rejections_retry_with_fewer_images_only_while_images_remain() {
    let mut retry = RequestSizeRetry::default();
    assert_eq!(
        retry.lowered_for(&too_large(), rejected(5)),
        Some(RequestByteLimit::new(30_000))
    );
    assert_eq!(
        retry.lowered_for(&too_large(), rejected(3)),
        Some(RequestByteLimit::new(30_000))
    );
    assert_eq!(
        retry.lowered_for(&too_large(), rejected(2)),
        Some(RequestByteLimit::new(30_000))
    );
    assert_eq!(retry.lowered_for(&too_large(), rejected(2)), None);

    let mut retry = RequestSizeRetry::default();
    assert!(retry.lowered_for(&too_large(), rejected(3)).is_some());
    assert_eq!(retry.lowered_for(&too_large(), rejected(3)), None);

    let mut retry = RequestSizeRetry::default();
    assert!(retry.lowered_for(&too_large(), rejected(3)).is_some());
    assert_eq!(retry.lowered_for(&too_large(), rejected(4)), None);

    let mut retry = RequestSizeRetry::default();
    assert!(retry.lowered_for(&too_large(), rejected(1)).is_some());
    retry.restart();
    assert!(retry.lowered_for(&too_large(), rejected(2)).is_some());

    let mut retry = RequestSizeRetry::default();
    assert_eq!(retry.lowered_for(&too_large(), rejected(0)), None);
    assert_eq!(
        retry.lowered_for(
            &too_large(),
            RejectedRequest {
                replay_safe: false,
                ..rejected(3)
            }
        ),
        None
    );
    assert_eq!(
        retry.lowered_for(
            &too_large(),
            RejectedRequest {
                cancelled: true,
                ..rejected(3)
            }
        ),
        None
    );
    assert_eq!(
        retry.lowered_for(
            &too_large(),
            RejectedRequest {
                serialized_bytes: None,
                ..rejected(3)
            }
        ),
        None
    );
    assert_eq!(
        retry.lowered_for(&ProviderError::BadRequest("input is too long".to_owned()), rejected(3)),
        None
    );
    assert!(RequestByteLimit::below_rejected(33_829_735).bytes() < 33_829_735);
}
