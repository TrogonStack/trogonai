//! File bytes remain visible text when a full diff reaches a terminal.

use trogonai_harness_text::{
    FileChangeFullView, FormatStyles, format_change_full_diff, format_persisted_change_payload,
};
use trogonai_harness_types::{
    CommittedFileContent, CommittedFileKind, CommittedFilePresentation, DiffStat, ToolCallId, ToolLifecycleId, TurnId,
};

#[test]
fn full_diff_preserves_text_without_interpreting_file_control_sequences() {
    let before = b"keep\tx\r\n\x1b[2J\x1b[Hclear\n\xc2\x9b31mcsi\n\xff\xfe\x00\xc3(\nold\ntail\n";
    let after = b"keep\tx\r\n\x1b[2J\x1b[Hclear\n\xc2\x9b31mcsi\n\xff\xfe\x00\xc3(\nnew \x1b]0;title\x07\ntail\n";
    let lifecycle = ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("edit").unwrap());
    let styles = FormatStyles::default().with_line_colors("", "", "").with_reset("");
    let diff = format_change_full_diff(
        Some(before),
        Some(FileChangeFullView {
            after_content: after,
            lifecycle_id: &lifecycle,
        }),
        &styles,
    )
    .unwrap()
    .unwrap();
    let text = std::str::from_utf8(diff.content()).expect("rendered bytes must be valid UTF-8");
    assert!(!text.chars().any(|c| c.is_control() && c != '\n' && c != '\t'));
    assert!(text.contains("keep\tx"));
    assert!(text.contains("\\x1b[2J\\x1b[Hclear"));
    assert!(text.contains("\\u{009b}31mcsi"));
    assert!(text.contains("\\xff\\xfe\\x00\\xc3("));
    assert!(text.contains("new \\x1b]0;title\\x07"));
    assert_eq!(diff.lifecycle_id(), &lifecycle);
}

#[test]
fn restored_full_diff_matches_live_rendering_without_double_escaping() {
    let lifecycle = ToolLifecycleId::new(TurnId::new(1), ToolCallId::new("edit").unwrap());
    let styles = FormatStyles::default().with_line_colors("", "", "").with_reset("");
    for row in [
        "\x1b[2J",
        "\x1b]52;c;data\x07",
        "\u{009b}31m",
        "a\0b",
        "a\rb",
        "a\tb",
        "literal \\x1b",
        "普通🙂",
    ] {
        let before = format!("{row}\r\nold\ntail\n");
        let after = format!("{row}\r\nnew\ntail\n");
        let live = format_change_full_diff(
            Some(before.as_bytes()),
            Some(FileChangeFullView {
                after_content: after.as_bytes(),
                lifecycle_id: &lifecycle,
            }),
            &styles,
        )
        .unwrap()
        .unwrap();
        let mut saved = CommittedFilePresentation::new(
            "file.txt",
            CommittedFileKind::Edited,
            vec![],
            DiffStat {
                additions: 1,
                deletions: 1,
            },
        )
        .from_call(lifecycle.clone());
        saved.previous_content = Some(CommittedFileContent::inline(before));
        saved.after_content = Some(CommittedFileContent::inline(after));
        let reopened: CommittedFilePresentation = serde_json::from_slice(&serde_json::to_vec(&saved).unwrap()).unwrap();
        let restored = format_persisted_change_payload(&reopened, &styles)
            .unwrap()
            .full
            .unwrap();
        assert_eq!(restored, live);
        let text = std::str::from_utf8(restored.content()).unwrap();
        assert!(!text.chars().any(|c| c.is_control() && c != '\n' && c != '\t'));
        if row == "literal \\x1b" {
            assert!(text.contains(row));
            assert!(!text.contains("\\\\x1b"));
        }
    }
}
