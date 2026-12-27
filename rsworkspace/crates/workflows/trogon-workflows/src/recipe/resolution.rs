use anyhow::{Context, Result, bail, ensure};
use cap_std::fs::Dir;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use super::{Recipe, compiler, validate};

/// Explicit trusted directories, ordered workspace, user, synchronized.
#[derive(Default, Debug, Clone)]
pub struct RecipePaths {
    pub search: Vec<PathBuf>,
    pub bundled: Option<PathBuf>,
}

impl RecipePaths {
    pub fn load(&self, path: &Path) -> Result<Recipe> {
        let recipe = compiler::compile(path, self)?;
        validate(&recipe)?;
        Ok(recipe)
    }
}

pub(super) struct Location {
    root: usize,
    pub path: PathBuf,
}

impl Location {
    pub fn root(path: &Path) -> Self {
        Self {
            root: 0,
            path: path.to_owned(),
        }
    }
}

pub(super) struct Sources {
    roots: Vec<(PathBuf, Dir)>,
    bundle: Option<usize>,
}

impl Sources {
    pub fn open(root: &Path, paths: &RecipePaths) -> Result<Self> {
        let roots = std::iter::once(root)
            .chain(paths.search.iter().chain(&paths.bundled).map(PathBuf::as_path))
            .map(|path| {
                Ok((
                    path.canonicalize()?,
                    Dir::open_ambient_dir(path, cap_std::ambient_authority())?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        let bundle = paths.bundled.as_ref().map(|_| roots.len() - 1);
        Ok(Self { roots, bundle })
    }

    pub fn dir(&self, file: &Location) -> &Dir {
        &self.roots[file.root].1
    }

    fn find(&self, candidates: impl Iterator<Item = Location>) -> Result<Location> {
        for file in candidates {
            match self.dir(&file).metadata(&file.path) {
                Ok(_) => return Ok(file),
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(e.into()),
            }
        }
        bail!("include not found in configured recipe directories")
    }

    pub fn resolve(&self, parent: &Location, path: &Path) -> Result<Location> {
        let text = path.to_str().context("invalid include path")?;
        if let Some(name) = text.strip_prefix("bundled://") {
            ensure!(
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')),
                "invalid bundled name"
            );
            let root = self.bundle.context("no bundled recipe directory configured")?;
            return self.find(["json", "yaml", "yml"].into_iter().map(|ext| Location {
                root,
                path: format!("{name}.workflow.{ext}").into(),
            }));
        }
        let search = 0..self.bundle.unwrap_or(self.roots.len());
        if path.is_absolute() {
            return self.find(search.filter_map(|root| {
                path.strip_prefix(&self.roots[root].0).ok().map(|relative| Location {
                    root,
                    path: relative.to_owned(),
                })
            }));
        }
        let beside = Location {
            root: parent.root,
            path: parent.path.parent().context("invalid source")?.join(path),
        };
        self.find(std::iter::once(beside).chain(search.map(|root| Location {
            root,
            path: path.to_owned(),
        })))
    }
}
