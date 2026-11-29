use super::*;

#[test]
fn an_edit_changes_a_stamp_and_a_missing_file_has_none() {
    let directory = std::env::temp_dir().join(format!("trogonai-stamp-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("temp dir");
    let rc = directory.join(".bashrc");
    assert_eq!(NativeStartupFileStamps.stamp(&rc), None);
    std::fs::write(&rc, "a").expect("write");
    let before = NativeStartupFileStamps.stamp(&rc).expect("stamp");
    std::fs::write(&rc, "ab").expect("write");
    let after = NativeStartupFileStamps.stamp(&rc).expect("stamp");
    assert_ne!(before, after);
    std::fs::remove_dir_all(&directory).expect("cleanup");
}
