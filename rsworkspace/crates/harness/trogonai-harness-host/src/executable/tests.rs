use super::*;

struct Reported(PathBuf);

impl RunningExecutable for Reported {
    fn reported_path(&self) -> Result<PathBuf, ExecutablePathError> {
        Ok(self.0.clone())
    }
}

#[test]
fn a_binary_that_has_already_been_replaced_still_names_the_file_it_replaced() {
    assert_eq!(
        without_deleted_marker(Path::new("/usr/local/bin/trogonai (deleted)")),
        Path::new("/usr/local/bin/trogonai")
    );
}

#[test]
fn a_path_carrying_no_marker_is_left_exactly_as_it_was_reported() {
    assert_eq!(
        without_deleted_marker(Path::new("/usr/local/bin/trogonai")),
        Path::new("/usr/local/bin/trogonai")
    );
    assert_eq!(
        Reported(PathBuf::from("/usr/local/bin/trogonai"))
            .path()
            .expect("a reported path"),
        Path::new("/usr/local/bin/trogonai")
    );
}
