use std::path::Path;

use async_trait::async_trait;

use super::*;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\ntrogonai-image-small";

struct Holding(Result<Option<Vec<u8>>, ClipboardError>);

#[async_trait]
impl Clipboard for Holding {
    async fn copy(&self, _text: &str) -> Result<(), ClipboardError> {
        Ok(())
    }

    async fn copy_file(&self, _path: &Path) -> Result<(), ClipboardError> {
        Ok(())
    }

    async fn image(&self) -> Result<Option<Vec<u8>>, ClipboardError> {
        self.0.clone()
    }
}

fn pasted(held: Result<Option<Vec<u8>>, ClipboardError>) -> ClipboardImage {
    futures_executor::block_on(load_clipboard_image(&Holding(held))).expect("the clipboard holds a picture")
}

fn refused(held: Result<Option<Vec<u8>>, ClipboardError>) -> ClipboardImageError {
    futures_executor::block_on(load_clipboard_image(&Holding(held))).expect_err("there is nothing to paste")
}

#[test]
fn a_picture_on_the_clipboard_becomes_an_attachment_with_no_path_and_no_id() {
    let image = pasted(Ok(Some(PNG.to_vec())));

    assert_eq!(image.attachment.id, 0);
    assert_eq!(image.attachment.path, "");
    assert_eq!(image.attachment.media_type, "image/png");
    assert_eq!(image.bytes, PNG);
}

#[test]
fn the_format_is_the_one_the_bytes_admit_to() {
    let image = pasted(Ok(Some(b"\xff\xd8\xffa small jpeg".to_vec())));

    assert_eq!(image.attachment.media_type, "image/jpeg");
}

#[test]
fn the_bytes_go_with_the_attachment_because_nothing_else_holds_them() {
    let image = pasted(Ok(Some(PNG.to_vec())));
    let bytes = image.bytes.clone();
    let attachment = image.into_attachment();

    assert_eq!(bytes, PNG);
    assert_eq!(attachment.media_type, "image/png");
}

#[test]
fn a_clipboard_with_nothing_on_it_has_no_image() {
    assert_eq!(refused(Ok(None)), ClipboardImageError::NoImage);
    assert_eq!(refused(Ok(None)).label(), "NoClipboardImage");
}

#[test]
fn a_clipboard_that_broke_is_told_apart_from_a_host_without_one() {
    assert_eq!(
        refused(Err(ClipboardError::Unsupported)),
        ClipboardImageError::Unsupported
    );
    assert_eq!(refused(Err(ClipboardError::Failed)), ClipboardImageError::NoImage);
}

#[test]
fn bytes_that_are_not_a_picture_are_not_pasted() {
    assert_eq!(
        refused(Ok(Some(b"just some text".to_vec()))),
        ClipboardImageError::UnsupportedFormat
    );
}

#[test]
fn a_picture_past_the_ceiling_is_refused_before_its_format_is_asked_for() {
    let mut huge = PNG.to_vec();
    huge.resize(MAX_IMAGE_BYTES + 1, 0);

    assert_eq!(refused(Ok(Some(huge))), ClipboardImageError::TooLarge);
}
