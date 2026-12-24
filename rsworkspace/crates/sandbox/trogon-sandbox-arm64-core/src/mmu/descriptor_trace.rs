use super::descriptor::Descriptor;

#[derive(Clone, Copy)]
pub(super) enum DescriptorTrace {
    Recording { entries: [Descriptor; 4], len: usize },
    Overflow,
}

impl Default for DescriptorTrace {
    fn default() -> Self {
        Self::Recording {
            entries: [Descriptor::default(); 4],
            len: 0,
        }
    }
}

impl DescriptorTrace {
    pub(super) fn record(&mut self, offset: usize, value: u64) {
        match self {
            Self::Recording { entries, len } if *len < entries.len() => {
                entries[*len] = Descriptor::new(offset, value);
                *len += 1;
            }
            _ => *self = Self::Overflow,
        }
    }

    pub(super) fn cacheable(&self) -> bool {
        self.descriptors().is_some()
    }

    pub(super) fn matches(&self, ram: &[u8]) -> bool {
        self.descriptors()
            .is_some_and(|entries| entries.iter().all(|entry| entry.matches(ram)))
    }

    fn descriptors(&self) -> Option<&[Descriptor]> {
        match self {
            Self::Recording { entries, len } if *len != 0 => entries.get(..*len),
            _ => None,
        }
    }
}
