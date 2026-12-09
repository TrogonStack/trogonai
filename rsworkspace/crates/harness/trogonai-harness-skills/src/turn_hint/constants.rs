pub(super) const LEAD: &str = "Installed skills whose descriptions share words with this request:";

pub(super) const CLOSING: &str = concat!(
    "If one covers this request, load it with the skill tool before you answer. ",
    "A skill can define a familiar term differently from its common meaning, ",
    "so load it even when you think you already know the answer."
);

/// How many skills one hint names, best matches first. Word overlap cannot
/// tell the skill holding the rules from a generic neighbour that shares more
/// words, so leave room for several near matches.
pub(super) const MAX_HINTED_SKILLS: usize = 6;

/// Shorter words ("a", "of", "to", "Q1") match too much to mean anything.
pub(super) const MIN_WORD_BYTES: usize = 3;

/// Words common to requests and skill descriptions alike, which would make
/// every skill look relevant.
pub(super) const STOP_WORDS: &[&str] = &[
    "about", "after", "all", "and", "any", "are", "before", "but", "can", "did", "does", "for", "from", "has", "have",
    "help", "how", "into", "its", "just", "need", "not", "our", "out", "please", "should", "such", "that", "the",
    "their", "them", "then", "there", "these", "this", "use", "using", "was", "what", "when", "where", "which", "who",
    "why", "will", "with", "would", "write", "you", "your",
];
