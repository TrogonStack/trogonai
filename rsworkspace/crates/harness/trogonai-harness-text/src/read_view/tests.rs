use super::*;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

fn source(bytes: &[u8]) -> ReadSource<'_> {
    ReadSource {
        path: "a.bin",
        bytes,
        file_len: bytes.len() as u64,
        whole_file: true,
        window: LineWindow::first_page(),
        full_view: true,
        limits: ReadLimits::DEFAULT,
        image_budget: MAX_ATTACH_IMAGE_BYTES,
    }
}

#[test]
fn text_is_numbered_and_its_snapshot_is_what_gets_hashed() {
    let view = ReadView::of(source(b"one\ntwo\n"));

    assert_eq!(view.body, "<path>a.bin</path>\n<content>\n1: one\n2: two\n</content>");
    assert_eq!(view.coverage, ReadCoverage::FileShown);
    assert_eq!(view.observed, Some(&b"one\ntwo\n"[..]));
    assert_eq!(view.image, None);
}

#[test]
fn a_whole_image_within_the_budget_is_attached() {
    let view = ReadView::of(source(PNG));

    assert_eq!(view.image, Some(("image/png", PNG)));
    assert_eq!(view.coverage, ReadCoverage::FileShown);
    assert_eq!(view.observed, Some(PNG));
    assert!(view.body.contains("image attached (image/png, 16 bytes)"));
}

#[test]
fn an_image_over_the_budget_names_the_budget_and_records_no_read() {
    let view = ReadView::of(ReadSource {
        image_budget: 4,
        ..source(PNG)
    });

    assert_eq!(view.image, None);
    assert_eq!(view.observed, None);
    assert_eq!(view.coverage, ReadCoverage::Partial);
    assert!(
        view.body
            .contains("image not attached: image/png is 16 bytes, over the 4-byte attach limit")
    );
}

#[test]
fn an_image_read_through_a_window_is_omitted_as_binary() {
    let view = ReadView::of(ReadSource {
        full_view: false,
        ..source(PNG)
    });

    assert_eq!(
        view.body,
        "<path>a.bin</path>\n<content>binary or non-utf8 file omitted (16 bytes)</content>"
    );
    assert_eq!(view.observed, None);
}

#[test]
fn a_capped_snapshot_cut_inside_a_character_still_reads_as_text() {
    let cut = [b'a', b'\n', "é".as_bytes()[0]];
    let view = ReadView::of(ReadSource {
        bytes: &cut,
        file_len: 40,
        whole_file: false,
        ..source(b"")
    });

    assert_eq!(view.coverage, ReadCoverage::Partial);
    assert_eq!(view.observed, Some(&b"a\n"[..]));
    assert!(view.body.contains("1: a\n"));
}
