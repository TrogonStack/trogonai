use super::*;

#[test]
fn only_the_four_bytes_the_contract_trims_are_trimmed() {
    assert_eq!(trim_ascii(" \t\r\nkept\r\n\t "), "kept");
    assert_eq!(trim_ascii_start(" \r\n kept \n"), "kept \n");
    assert_eq!(
        trim_ascii("\u{b}\u{a0}kept\u{a0}"),
        "\u{b}\u{a0}kept\u{a0}",
        "a Unicode-aware trim would eat these and change what an empty draft is",
    );
}
