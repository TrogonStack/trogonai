use super::*;

fn undetermined() -> ConversationLanguage {
    ConversationLanguage::default()
}

#[test]
fn a_sentence_in_one_alphabet_is_named_by_that_alphabet() {
    assert_eq!(
        infer_conversation_language("puoi aprire la landing page", &undetermined()).as_str(),
        "und-Latn"
    );
}

#[test]
fn kana_settles_the_language_rather_than_the_script() {
    assert_eq!(
        infer_conversation_language("ランディングページを開いて", &undetermined()).as_str(),
        "ja"
    );
}

#[test]
fn han_alone_names_a_script_because_several_languages_write_it() {
    assert_eq!(
        infer_conversation_language("打开首页", &undetermined()).as_str(),
        "und-Hani"
    );
}

#[test]
fn kana_outweighs_the_han_characters_beside_it() {
    assert_eq!(
        infer_conversation_language("東京の日本語を話す", &undetermined()).as_str(),
        "ja"
    );
}

#[test]
fn hangul_settles_the_language_before_anything_is_counted() {
    assert_eq!(
        infer_conversation_language("홈페이지를 열어 줘 abcdefghij", &undetermined()).as_str(),
        "ko"
    );
}

#[test]
fn an_abjad_is_named_by_its_script() {
    assert_eq!(
        infer_conversation_language("افتح الصفحة الرئيسية", &undetermined()).as_str(),
        "und-Arab"
    );
}

#[test]
fn a_message_with_no_letters_leaves_the_language_where_it_was() {
    assert_eq!(
        infer_conversation_language("12345 !!!", &tag("und-Latn")).as_str(),
        "und-Latn"
    );
}

#[test]
fn a_message_with_no_letters_at_all_does_not_invent_one() {
    assert_eq!(
        infer_conversation_language("12345 !!!", &undetermined()).as_str(),
        "und"
    );
}

#[test]
fn two_scripts_used_equally_often_decide_nothing() {
    assert_eq!(infer_conversation_language("abc абв", &undetermined()).as_str(), "und");
}

#[test]
fn the_script_used_more_wins_over_the_one_used_less() {
    assert_eq!(
        infer_conversation_language("abcd абв", &undetermined()).as_str(),
        "und-Latn"
    );
    assert_eq!(
        infer_conversation_language("abc абвг", &undetermined()).as_str(),
        "und-Cyrl"
    );
}

#[test]
fn a_script_nobody_counts_is_evidence_of_nothing() {
    assert_eq!(
        infer_conversation_language("\u{10A0}\u{10A1}", &undetermined()).as_str(),
        "und"
    );
}

#[test]
fn every_counted_script_answers_with_its_own_tag() {
    let cases = [
        ("שלום עולם", "und-Hebr"),
        ("Γειά σου κόσμε", "und-Grek"),
        ("नमस्ते दुनिया", "und-Deva"),
        ("สวัสดีชาวโลก", "und-Thai"),
        ("привет мир", "und-Cyrl"),
    ];
    for (text, expected) in cases {
        assert_eq!(
            infer_conversation_language(text, &undetermined()).as_str(),
            expected,
            "{text}"
        );
    }
}
