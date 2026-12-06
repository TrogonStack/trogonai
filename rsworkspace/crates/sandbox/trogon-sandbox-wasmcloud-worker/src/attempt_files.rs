use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use uuid::Uuid;

pub(crate) fn directory_for(ledger: &Path) -> PathBuf {
    let mut directory = OsString::from(ledger.as_os_str());
    directory.push(".wasmcloud");
    PathBuf::from(directory)
}

pub(crate) fn prepare_directory(directory: &Path) -> io::Result<()> {
    fs::create_dir_all(directory)?;
    let parent = directory
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    File::open(parent)?.sync_all()
}

fn record_path(directory: &Path, key: &str) -> io::Result<PathBuf> {
    if key.is_empty()
        || !key.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        || key == "."
        || key == ".."
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid attempt file name"));
    }
    Ok(directory.join(key))
}

pub(crate) fn read(directory: &Path, key: &str) -> io::Result<Option<String>> {
    match fs::read_to_string(record_path(directory, key)?) {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn write(directory: &Path, key: &str, value: &str) -> io::Result<()> {
    fs::create_dir_all(directory)?;
    let path = record_path(directory, key)?;
    // A crashed writer can leave a temporary file, which is ignored when recovering the journal.
    let tmp = directory.join(format!(".{}", Uuid::new_v4()));
    let result = (|| {
        let mut file = OpenOptions::new().create_new(true).write(true).open(&tmp)?;
        file.write_all(value.as_bytes())?;
        file.sync_all()?;
        fs::rename(&tmp, path)?;
        File::open(directory)?.sync_all()?;
        if let Some(parent) = directory.parent().filter(|parent| !parent.as_os_str().is_empty()) {
            File::open(parent)?.sync_all()?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

pub(crate) fn remove(directory: &Path, key: &str) -> io::Result<()> {
    match fs::remove_file(record_path(directory, key)?) {
        Ok(()) => File::open(directory)?.sync_all(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub(crate) fn entries(directory: &Path) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut names = Vec::new();
    for entry in entries {
        let entry = entry?;
        if let Ok(name) = entry.file_name().into_string()
            && !name.starts_with('.')
            && entry.file_type()?.is_file()
        {
            names.push(name);
        }
    }
    Ok(names)
}
