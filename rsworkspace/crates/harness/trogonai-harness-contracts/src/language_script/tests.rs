use super::*;

#[test]
fn paired_prose_profiles_preserve_both_existing_language_views() {
    let samples = [
        "",
        "English response with sparse 界 markers.",
        "次にロックファイルを確認します。 English identifiers.",
        "Сначала проверим файл. Then inspect it.",
        "한국어 응답 and English text.",
        "English `日本語 code` (quoted 中文) \"Русский\" prose.",
        "English “中文” {日本語 [nested]} prose.",
    ];
    for text in samples {
        let pair = profile_prose_pair(text);
        assert_eq!(profile_prose(text), pair.all, "{text}");
        assert_eq!(profile_non_latin_prose(text), pair.non_latin, "{text}");
    }

    let malformed = b"\xff invalid \xe3\x81";
    let pair = profile_prose_pair_bytes(malformed);
    assert_eq!(profile_prose_bytes(malformed), pair.all);
    assert_eq!(profile_non_latin_prose_bytes(malformed), pair.non_latin);

    assert_eq!(
        profile_prose_pair("abc中文").all,
        Profile {
            script: Some(Script::Latin),
            letters: 5,
            dominant_letters: 3,
        }
    );
    assert_eq!(
        profile_prose_pair("abc中文").non_latin,
        Profile {
            script: Some(Script::Han),
            letters: 2,
            dominant_letters: 2,
        }
    );
}

#[test]
fn profile_preserves_session_inference_semantics() {
    assert_eq!(profile("a").script, Some(Script::Latin));
    assert_eq!(profile("資料を確認").script, Some(Script::Japanese));
    assert_eq!(profile("파일 A").script, Some(Script::Hangul));
    assert!(profile("aя").script.is_none());
    assert!(profile("1234").script.is_none());
}

#[test]
fn prose_profile_excludes_code_identifiers_and_quoted_data() {
    let chinese_with_packages =
        "接下来我将检查项目中的锁文件（如 package-lock.json、Cargo.lock、Pipfile.lock 等）及其对应的清单文件。";
    assert_eq!(profile_prose(chinese_with_packages).script, Some(Script::Han));

    let english_with_quote =
        "The command failed with the quoted message ‘锁文件已损坏’, so I will inspect the lockfile.";
    assert_eq!(profile_prose(english_with_quote).script, Some(Script::Latin));

    let english_after_code = "```zig\nconst причина = true;\n```\nI will inspect the lockfile next.";
    assert_eq!(profile_prose(english_after_code).script, Some(Script::Latin));

    let chinese_with_identifiers = "我将检查 lockfile 和 dependency manifest，查找损坏问题。";
    let non_latin = profile_non_latin_prose(chinese_with_identifiers);
    assert_eq!(non_latin.script, Some(Script::Han));
    assert!(non_latin.dominant_letters >= 8);
}
