//! Generated command lines for the lexer and classifier targets.

use arbitrary::Arbitrary;

#[derive(Debug, Clone, Arbitrary)]
pub enum Fragment {
    Known(u8),
    Bytes(Vec<u8>),
}

impl Fragment {
    pub fn push_into(&self, known: &[&str], raw_limit: usize, out: &mut Vec<u8>) {
        match self {
            Self::Known(index) => out.extend_from_slice(known[usize::from(*index) % known.len()].as_bytes()),
            Self::Bytes(bytes) => out.extend(bytes.iter().take(raw_limit)),
        }
    }
}

pub fn command(fragments: &[Fragment], known: &[&str], count: usize, raw_limit: usize) -> String {
    let mut bytes = Vec::new();
    for fragment in fragments.iter().take(count) {
        fragment.push_into(known, raw_limit, &mut bytes);
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

pub fn is_within(outer: &str, inner: &str) -> bool {
    let start = inner.as_ptr() as usize;
    let outer_start = outer.as_ptr() as usize;
    start >= outer_start && start + inner.len() <= outer_start + outer.len()
}
