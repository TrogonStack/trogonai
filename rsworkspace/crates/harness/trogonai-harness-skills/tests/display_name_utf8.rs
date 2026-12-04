//! Skill display metadata may cross byte limits inside a UTF-8 scalar.

use trogonai_harness_skills::{CONTENT_NAME_PREFIX, MAX_NAME_BYTES, display_name_from_output};

#[test]
fn multibyte_metadata_across_the_scan_limit_preserves_a_valid_display_name() {
    let scan_limit = MAX_NAME_BYTES * 6 + 1;
    for field in ["location", "resource"] {
        for scalar in ['é', '中', '\u{1d11e}'] {
            for split in 1..scalar.len_utf8() {
                let mut rest = format!("workflow\" {field}=\"");
                rest.push_str(&"a".repeat(scan_limit - split - rest.len()));
                rest.push(scalar);
                rest.push_str("\">body");
                let output = format!("{CONTENT_NAME_PREFIX}{rest}");
                let mut buffer = [0; MAX_NAME_BYTES];
                assert_eq!(display_name_from_output(&output, &mut buffer), Some("workflow"));
            }
        }
    }
}

#[test]
fn multibyte_unclosed_names_across_the_scan_limit_are_rejected() {
    let scan_limit = MAX_NAME_BYTES * 6 + 1;
    for scalar in ['é', '中', '\u{1d11e}'] {
        for split in 1..scalar.len_utf8() {
            let output = format!("{CONTENT_NAME_PREFIX}{}{scalar}", "a".repeat(scan_limit - split));
            let mut buffer = [0; MAX_NAME_BYTES];
            assert_eq!(display_name_from_output(&output, &mut buffer), None);
        }
    }
}
