use std::collections::BTreeMap;
use std::collections::btree_map;

use crate::{ManifestDiff, ManifestEntry, ManifestParseError};

/// Paths, as the sandbox addresses them, mapped to their fingerprints in path order.
#[derive(Debug, Clone, Default, Eq, PartialEq)]
pub struct Manifest(BTreeMap<String, ManifestEntry>);

impl Manifest {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses `stat -c '%F|%s|%y|%n'` lines. A name may contain `|`, so the name is the rest.
    /// Blank lines are ignored. A line without four fields, or a file line whose size is not a
    /// number, is an error: a listing that cannot be read is never treated as a smaller tree.
    pub fn from_stat_output(text: &str) -> Result<Self, ManifestParseError> {
        let mut out = Self::new();
        for (index, line) in text.lines().enumerate() {
            if line.is_empty() {
                continue;
            }
            let line_number = index + 1;
            let mut fields = line.splitn(4, '|');
            let (Some(kind), Some(size), Some(stamp), Some(name)) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                return Err(ManifestParseError::MissingFields { line: line_number });
            };
            let entry = if kind.contains("directory") {
                ManifestEntry::directory()
            } else {
                let size = size.trim().parse().map_err(|_| ManifestParseError::BadSize {
                    line: line_number,
                    size: size.to_string(),
                })?;
                ManifestEntry::file(size, Some(stamp.to_string()), None)
            };
            out.insert(name.to_string(), entry);
        }
        Ok(out)
    }

    pub fn insert(&mut self, path: impl Into<String>, entry: ManifestEntry) -> Option<ManifestEntry> {
        self.0.insert(path.into(), entry)
    }

    pub fn get(&self, path: &str) -> Option<&ManifestEntry> {
        self.0.get(path)
    }

    pub fn contains_path(&self, path: &str) -> bool {
        self.0.contains_key(path)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn iter(&self) -> btree_map::Iter<'_, String, ManifestEntry> {
        self.0.iter()
    }

    /// Compares this manifest, taken earlier, with `after`. A path whose kind flipped between
    /// file and directory counts as modified, since the path exists in both.
    pub fn diff(&self, after: &Self) -> ManifestDiff {
        let mut out = ManifestDiff::default();
        for (path, entry) in &after.0 {
            match self.0.get(path) {
                None => out.added.push(path.clone()),
                Some(old) if entry.changed_from(old) => out.modified.push(path.clone()),
                Some(_) => {}
            }
        }
        for path in self.0.keys() {
            if !after.0.contains_key(path) {
                out.deleted.push(path.clone());
            }
        }
        out
    }
}

impl FromIterator<(String, ManifestEntry)> for Manifest {
    fn from_iter<T: IntoIterator<Item = (String, ManifestEntry)>>(iter: T) -> Self {
        Self(iter.into_iter().collect())
    }
}

impl<'a> IntoIterator for &'a Manifest {
    type Item = (&'a String, &'a ManifestEntry);
    type IntoIter = btree_map::Iter<'a, String, ManifestEntry>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}
