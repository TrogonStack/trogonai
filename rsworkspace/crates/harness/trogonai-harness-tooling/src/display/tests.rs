use super::*;

#[test]
fn a_file_read_shows_the_file_and_not_the_envelope_around_it() {
    assert_eq!(
        content_for_display("<path>README.md</path>\n<content>\n1: alpha\n2: beta\n</content>"),
        "1: alpha\n2: beta"
    );
}

#[test]
fn output_that_is_not_an_envelope_is_shown_exactly_as_it_came() {
    let unclosed = "<path>README.md</path>\n<content>missing close";
    assert_eq!(content_for_display(unclosed), unclosed);
    assert_eq!(content_for_display("plain output"), "plain output");
    assert_eq!(content_for_display("<path>no close"), "<path>no close");
}

#[test]
fn a_body_with_no_path_is_still_unwrapped() {
    assert_eq!(content_for_display("<content>\nbody\n</content>"), "body");
}

#[test]
fn a_closing_tag_in_the_middle_does_not_end_the_body_early() {
    assert_eq!(
        content_for_display("<content>\na</content>b\n</content>"),
        "a</content>b"
    );
}
