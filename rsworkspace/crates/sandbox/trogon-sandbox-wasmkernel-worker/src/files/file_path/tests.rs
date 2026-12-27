use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn a_path_keeps_its_text_and_gets_an_absolute_form() -> TestResult {
    for (given, absolute, folder, name) in [
        ("notes", "/srv/notes", "/srv", "notes"),
        ("-rf", "/srv/-rf", "/srv", "-rf"),
        ("a b/it's\n", "/srv/a b/it's\n", "/srv/a b", "it's\n"),
        ("/etc/hosts", "/etc/hosts", "/etc", "hosts"),
        ("/hosts/", "/hosts/", "/", "hosts"),
        ("/", "/", "/", "/"),
    ] {
        let path = FilePath::new("/srv", given)?;
        let got = (path.given(), path.absolute(), path.folder(), path.name());
        assert_eq!(got, (given, absolute, folder, name));
    }
    Ok(())
}

#[test]
fn no_spelling_of_the_root_folder_passes_for_something_else() -> TestResult {
    for root in ["/", "//", "/.", "/etc/..", "/../..", "..", "./.."] {
        let path = FilePath::new("/srv", root)?;
        assert!(matches!(path.below_root(), Err(FileError::Root)), "{root}");
    }
    FilePath::new("/srv", "../etc")?.below_root()?;
    Ok(())
}

#[test]
fn an_empty_path_and_a_nul_are_refused() {
    for path in ["", "a\0b"] {
        assert!(matches!(FilePath::new("/srv", path), Err(FileError::InvalidPath)));
    }
}
