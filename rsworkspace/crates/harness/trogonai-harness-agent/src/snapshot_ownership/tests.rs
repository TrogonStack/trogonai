use std::sync::Mutex;

use super::{ActivePromptSnapshotOwnership, Arc, ImageAttachment, SnapshotDiscarder};

#[derive(Debug, Default)]
struct Recorder {
    discarded: Mutex<Vec<String>>,
}

impl Recorder {
    fn taken(&self) -> Vec<String> {
        self.discarded
            .lock()
            .expect("no test panics while holding this")
            .clone()
    }
}

impl SnapshotDiscarder for Recorder {
    fn discard(&self, path: &str) {
        self.discarded
            .lock()
            .expect("no test panics while holding this")
            .push(path.to_owned());
    }
}

fn image(id: usize, snapshot: &str) -> ImageAttachment {
    ImageAttachment {
        id,
        path: format!("/read/from/{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: Some(snapshot.to_owned()),
        snapshot_sha256: None,
    }
}

#[test]
fn an_abandoned_turn_takes_its_snapshots_with_it() {
    let recorder = Arc::new(Recorder::default());
    {
        let _ownership = ActivePromptSnapshotOwnership::new(vec![image(1, "/snap/one.png")], recorder.clone());
    }
    assert_eq!(recorder.taken(), ["/snap/one.png"]);
}

#[test]
fn a_turn_that_was_handed_over_leaves_its_snapshots_alone() {
    let recorder = Arc::new(Recorder::default());
    {
        let mut ownership = ActivePromptSnapshotOwnership::new(vec![image(1, "/snap/one.png")], recorder.clone());
        let hold = ownership.handoff().expect("the turn attached an image");
        assert!(ownership.is_handed_off());
        hold.transfer();
    }
    assert!(recorder.taken().is_empty());
}

#[test]
fn the_history_holding_a_turn_keeps_its_snapshots_until_it_lets_go() {
    let recorder = Arc::new(Recorder::default());
    let held = {
        let mut ownership = ActivePromptSnapshotOwnership::new(vec![image(1, "/snap/one.png")], recorder.clone());
        ownership.handoff().expect("the turn attached an image")
    };
    assert!(recorder.taken().is_empty(), "the hold is still held");
    drop(held);
    assert_eq!(recorder.taken(), ["/snap/one.png"]);
}

#[test]
fn a_turn_hands_its_files_over_once() {
    let recorder = Arc::new(Recorder::default());
    let mut ownership = ActivePromptSnapshotOwnership::new(vec![image(1, "/snap/one.png")], recorder);
    assert!(ownership.handoff().is_some());
    assert!(ownership.handoff().is_none());
}

#[test]
fn a_turn_that_attached_nothing_has_nothing_to_hand_over() {
    let recorder = Arc::new(Recorder::default());
    let mut ownership = ActivePromptSnapshotOwnership::new(Vec::new(), recorder.clone());
    assert!(ownership.handoff().is_none());
    drop(ownership);
    assert!(recorder.taken().is_empty());
}

#[test]
fn a_preserved_turn_keeps_its_snapshots_without_handing_them_off() {
    let recorder = Arc::new(Recorder::default());
    let mut ownership = ActivePromptSnapshotOwnership::new(vec![image(1, "/snap/one.png")], recorder.clone());
    assert!(ownership.preserve());
    assert!(ownership.handoff().is_none());
    drop(ownership);
    assert!(recorder.taken().is_empty());
}

#[test]
fn nothing_is_deleted_twice_when_two_images_share_a_snapshot() {
    let recorder = Arc::new(Recorder::default());
    {
        let _ownership = ActivePromptSnapshotOwnership::new(
            vec![image(1, "/snap/one.png"), image(2, "/snap/one.png")],
            recorder.clone(),
        );
    }
    assert_eq!(recorder.taken(), ["/snap/one.png"]);
}
