use arbitrary::{Arbitrary, Unstructured};
use std::fs;
use std::path::{Path, PathBuf};

fn seed_files(target: &str) -> Vec<PathBuf> {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("seeds").join(target);
    let mut files: Vec<PathBuf> = fs::read_dir(&directory)
        .unwrap_or_else(|error| panic!("{}: {error}", directory.display()))
        .map(|entry| entry.expect("a directory entry").path())
        .collect();
    files.sort();
    assert!(!files.is_empty(), "{} holds no seeds", directory.display());
    files
}

fn decode<I: for<'a> Arbitrary<'a>>(file: &Path, bytes: &[u8]) -> I {
    I::arbitrary_take_rest(Unstructured::new(bytes)).unwrap_or_else(|error| {
        panic!(
            "{} no longer decodes ({error}); regenerate it from a fresh crash or delete it",
            file.display()
        )
    })
}

pub fn replay<I: for<'a> Arbitrary<'a>>(target: &str, check: impl Fn(&I)) {
    for file in seed_files(target) {
        let bytes = fs::read(&file).expect("a readable seed");
        check(&decode(&file, &bytes));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Undecodable;

    impl Arbitrary<'_> for Undecodable {
        fn arbitrary(_: &mut Unstructured<'_>) -> arbitrary::Result<Self> {
            Err(arbitrary::Error::IncorrectFormat)
        }
    }

    #[test]
    #[should_panic(expected = "seeds/gone/00-stale no longer decodes")]
    fn a_seed_that_no_longer_decodes_fails_and_names_the_file() {
        decode::<Undecodable>(Path::new("seeds/gone/00-stale"), b"x");
    }
}
