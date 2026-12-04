use super::*;

#[test]
fn evidence_distinguishes_clear_scripts() {
    assert_eq!(
        evidence("I will inspect the lockfile next.").script,
        Some(Script::Latin)
    );
    assert_eq!(evidence("我会先检查锁文件和依赖清单。").script, Some(Script::Han));
    assert_eq!(
        evidence("Сначала я проверю файл блокировки.").script,
        Some(Script::Cyrillic)
    );
    assert_eq!(
        evidence("次にロックファイルを確認します。").script,
        Some(Script::Japanese)
    );
    assert_eq!(
        evidence(
            "接下来我将检查项目中的锁文件（如 package-lock.json、Cargo.lock、Pipfile.lock 等）及其对应的清单文件。"
        )
        .script,
        Some(Script::Han)
    );
    assert_eq!(
        evidence("我将检查 lockfile 和 dependency manifest，查找损坏问题。").script,
        Some(Script::Han)
    );
    assert_eq!(
        evidence(&("English transcript payload with sparse 界 markers. ".repeat(16))).script,
        Some(Script::Latin)
    );
}

#[test]
fn expectation_follows_the_current_human_unless_a_switch_may_be_explicit() {
    assert_eq!(infer_expectation("The lockfile is broken again."), Some(Script::Latin));
    assert!(infer_expectation("请再次检查锁文件。").is_none());
    assert!(infer_expectation("Answer in Japanese and keep it short.").is_none());
    assert!(infer_expectation("Translate the error into Russian.").is_none());
    assert!(infer_expectation("Why did you answer in Chinese? Reply in English.").is_none());
    assert!(infer_expectation("Rispondi in giapponese.").is_none());
    assert!(infer_expectation("Antworte auf Japanisch.").is_none());
    assert!(infer_expectation("fix lockfile").is_none());
}

#[test]
fn decision_is_pure_conservative_and_bounded() {
    let expected = infer_expectation("The lockfile is broken again.");
    let matching = evidence("I will inspect the lockfile next.");
    let mismatching = evidence("我会先检查锁文件和依赖清单。");
    let mixed = evidence("abcd锁文件坏");

    assert_eq!(decide(DecisionInput::new(expected, matching)), Decision::Accept);
    assert_eq!(decide(DecisionInput::new(expected, mismatching)), Decision::RetryOnce);
    assert_eq!(
        decide(DecisionInput::new(expected, mismatching).after_correction()),
        Decision::FailWithoutCommit
    );
    assert_eq!(
        decide(DecisionInput::new(expected, mismatching).with_tool_calls()),
        Decision::AcceptWithoutProse
    );
    assert_eq!(
        decide(DecisionInput::new(expected, mismatching).cancelled()),
        Decision::Undecidable
    );
    assert_eq!(decide(DecisionInput::new(expected, mixed)), Decision::Undecidable);
    assert_eq!(decide(DecisionInput::new(None, matching)), Decision::Undecidable);
}

#[test]
fn evidence_tolerates_malformed_utf8_and_insufficient_text() {
    assert!(evidence("ok").script.is_none());
    assert_eq!(evidence_bytes(b"\xff\xfe broken").script, Some(Script::Latin));
}
