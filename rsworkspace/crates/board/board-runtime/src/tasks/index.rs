use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use async_nats::jetstream::kv;
use serde::{Deserialize, Serialize};

use super::{load, save};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub(super) struct Version(pub u64, pub u8);

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Link {
    Branch,
    Thread(String),
}

// One byte per level bounds every page to at most 256 child entries.
#[derive(Default, Serialize, Deserialize)]
struct Page {
    version: Version,
    children: BTreeMap<u8, Link>,
}

pub(super) struct Index<'a> {
    bucket: &'a kv::Store,
    prefix: String,
}

impl<'a> Index<'a> {
    pub fn new(bucket: &'a kv::Store, prefix: String) -> Self {
        Self { bucket, prefix }
    }

    fn key(&self, path: &[u8]) -> String {
        format!("{}.p{}", self.prefix, hex::encode(path))
    }

    pub async fn update(&self, path: &[u8], thread: Option<&str>, version: Version) -> Result<()> {
        ensure!(!path.is_empty(), "empty index path");
        let mut link = thread.map(|t| Link::Thread(t.to_owned()));
        for depth in (0..path.len()).rev() {
            let key = self.key(&path[..depth]);
            loop {
                let (rev, stored) = load::<Page>(self.bucket, &key).await?;
                let mut page = stored.unwrap_or_default();
                if page.version > version {
                    return Ok(());
                }
                if let Some(child) = link.as_ref() {
                    page.children.insert(path[depth], child.clone());
                } else {
                    page.children.remove(&path[depth]);
                }
                page.version = version;
                if save(self.bucket, &key, rev, &page).await? {
                    link = (!page.children.is_empty()).then_some(Link::Branch);
                    break;
                }
            }
        }
        Ok(())
    }

    pub async fn first(&self, limit: usize, through: Option<&[u8]>) -> Result<Vec<String>> {
        let mut pending = vec![(Vec::new(), Link::Branch)];
        let mut ids = vec![];
        while let Some((path, child)) = pending.pop() {
            if ids.len() >= limit || through.is_some_and(|end| path.as_slice() > end) {
                break;
            }
            match child {
                Link::Thread(id) => ids.push(id),
                Link::Branch => {
                    let (_, page) = load::<Page>(self.bucket, &self.key(&path)).await?;
                    for (byte, child) in page.unwrap_or_default().children.into_iter().rev() {
                        let mut next = path.clone();
                        next.push(byte);
                        pending.push((next, child));
                    }
                }
            }
        }
        Ok(ids)
    }
}
