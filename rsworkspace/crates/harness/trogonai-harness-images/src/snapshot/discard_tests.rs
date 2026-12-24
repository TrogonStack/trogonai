use std::cell::RefCell;

use super::{ImageAttachment, SnapshotDiscarder, discard_unreferenced_snapshots};

#[derive(Default)]
struct Recorder {
    discarded: RefCell<Vec<String>>,
}

impl SnapshotDiscarder for Recorder {
    fn discard(&self, path: &str) {
        self.discarded.borrow_mut().push(path.to_owned());
    }
}

fn image(id: usize, snapshot: Option<&str>) -> ImageAttachment {
    ImageAttachment {
        id,
        path: format!("/read/from/{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: snapshot.map(str::to_owned),
        snapshot_sha256: None,
    }
}

#[test]
fn a_snapshot_still_pointed_at_is_left_alone() {
    let recorder = Recorder::default();
    let kept = image(1, Some("/snap/one.png"));
    discard_unreferenced_snapshots(&recorder, std::slice::from_ref(&kept), std::slice::from_ref(&kept));
    assert!(recorder.discarded.borrow().is_empty());
}

#[test]
fn a_snapshot_nothing_points_at_is_let_go() {
    let recorder = Recorder::default();
    discard_unreferenced_snapshots(&recorder, &[image(1, Some("/snap/one.png"))], &[]);
    assert_eq!(recorder.discarded.borrow().as_slice(), ["/snap/one.png"]);
}

#[test]
fn two_images_sharing_one_snapshot_let_it_go_once() {
    let recorder = Recorder::default();
    let candidates = [image(1, Some("/snap/one.png")), image(2, Some("/snap/one.png"))];
    discard_unreferenced_snapshots(&recorder, &candidates, &[]);
    assert_eq!(recorder.discarded.borrow().as_slice(), ["/snap/one.png"]);
}

#[test]
fn an_image_that_was_never_snapshotted_has_nothing_to_let_go_of() {
    let recorder = Recorder::default();
    discard_unreferenced_snapshots(&recorder, &[image(1, None)], &[]);
    assert!(recorder.discarded.borrow().is_empty());
}
