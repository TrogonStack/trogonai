//! Omission notices must fit within the saved review budget.

use trogonai_harness_text::capture_review_lines;

#[test]
fn captured_review_rows_fit_their_serialized_budget() {
    for source in ["\n".repeat(400), "\0\"\\\t".repeat(400), "a".repeat(16_384)] {
        for budget in [2, 64, 128, 256, 1024, 4096] {
            let rows = capture_review_lines(None, source.as_bytes(), budget).unwrap();
            let encoded = serde_json::to_vec(&rows).unwrap();
            assert!(
                encoded.len() <= budget,
                "{} bytes exceeded budget {budget}",
                encoded.len()
            );
        }
    }
}

#[test]
fn a_truncated_review_discloses_omission_when_a_notice_fits() {
    for budget in [128, 192, 512] {
        let rows = capture_review_lines(None, "changed\n".repeat(400).as_bytes(), budget).unwrap();
        assert!(rows.last().is_some_and(|row| row.text().contains("not saved")));
    }
}
