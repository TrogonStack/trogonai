use std::path::Path;

use super::SessionFiles;

#[test]
fn a_session_keeps_its_transcript_and_log_in_its_own_directory() {
    let files = SessionFiles::in_directory(Path::new("/home/ada/.trogonai/sessions/s-1"));

    assert_eq!(
        files.transcript(),
        Path::new("/home/ada/.trogonai/sessions/s-1/transcript.json")
    );
    assert_eq!(
        files.log(),
        Path::new("/home/ada/.trogonai/sessions/s-1/transcript.log")
    );
}
