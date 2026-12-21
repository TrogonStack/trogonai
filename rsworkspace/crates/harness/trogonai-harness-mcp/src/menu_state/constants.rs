use super::Section;

pub(super) const SECTIONS: [Section; 4] = [Section::Servers, Section::Tools, Section::Resources, Section::Prompts];

/// The longest filter query the menu keeps in memory.
pub const MAX_QUERY_BYTES: usize = 128;
