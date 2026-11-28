use super::*;

#[test]
fn a_context_body_drops_the_legacy_marker_from_every_line() {
    assert_eq!(
        context_notice_body("[context] first\n[context] second\nalready semantic\n[context]\n"),
        "first\nsecond\nalready semantic\n\n",
    );
}

#[test]
fn a_body_with_nothing_to_strip_is_not_copied() {
    let text = "already semantic\nacross two lines";
    assert!(matches!(context_notice_body(text), Cow::Borrowed(_)));
    assert_eq!(context_notice_body(text), text);
}

#[test]
fn a_marker_that_is_not_a_prefix_is_left_where_it_is() {
    assert_eq!(
        context_notice_body("see [context] for the rest"),
        "see [context] for the rest",
    );
    assert_eq!(context_notice_body("[context]extra"), "[context]extra");
}

#[test]
fn each_tone_gets_a_distinct_notice_glyph() {
    assert_eq!(notice_glyph(NoticeTone::Information), "i");
    assert_eq!(notice_glyph(NoticeTone::Success), "✓");
    assert_eq!(notice_glyph(NoticeTone::Warning), "!");
    assert_eq!(notice_glyph(NoticeTone::Error), "✗");
    assert_eq!(notice_glyph(NoticeTone::Cancelled), "⊘");
    assert_eq!(notice_glyph(NoticeTone::Neutral), "*");
}

#[test]
fn a_notice_is_shown_everywhere_unless_it_says_otherwise() {
    let notice = SemanticNotice::new("compaction", NoticeTone::Information, "kept 12 turns");
    assert_eq!(notice.visibility, NoticeVisibility::CompactAndFull);
    assert_eq!(notice.topic, "compaction");
    assert_eq!(notice.body, "kept 12 turns");

    assert_eq!(notice.only_in_full().visibility, NoticeVisibility::FullOnly,);
}

#[test]
fn a_notice_survives_a_round_trip_through_json() {
    let notice = SemanticNotice::new("permissions", NoticeTone::Cancelled, "denied").only_in_full();
    let encoded = serde_json::to_string(&notice).expect("a notice encodes");
    assert!(encoded.contains("\"cancelled\""));
    assert!(encoded.contains("\"full_only\""));
    assert_eq!(
        serde_json::from_str::<SemanticNotice>(&encoded).expect("a notice decodes"),
        notice,
    );
}
