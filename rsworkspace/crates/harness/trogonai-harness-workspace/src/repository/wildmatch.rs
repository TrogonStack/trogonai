//! Git's wildmatch, the glob dialect ignore patterns are written in.

/// How a pattern treats slashes and letter case.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct MatchFlags {
    /// `*`, `?` and bracket expressions never match `/`, and `**` between
    /// slashes matches any number of directories.
    pub(crate) pathname: bool,
    /// ASCII case-insensitive matching.
    pub(crate) casefold: bool,
}

impl MatchFlags {
    pub(crate) const fn pathname(casefold: bool) -> Self {
        Self {
            pathname: true,
            casefold,
        }
    }

    pub(crate) const fn basename(casefold: bool) -> Self {
        Self {
            pathname: false,
            casefold,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Match,
    NoMatch,
    AbortAll,
    AbortToStarstar,
}

mod constants;
pub(crate) use constants::MAX_MATCH_STEPS;

/// Whether `text` matches `pattern`. Like git, a NUL byte ends either string.
pub(crate) fn wildmatch(pattern: &[u8], text: &[u8], flags: MatchFlags) -> bool {
    let mut budget = MAX_MATCH_STEPS;
    Matcher { pattern, text, flags }.run(0, 0, &mut budget) == Outcome::Match
}

const fn at(bytes: &[u8], index: usize) -> u8 {
    if index < bytes.len() { bytes[index] } else { 0 }
}

const fn is_glob_special(byte: u8) -> bool {
    matches!(byte, b'*' | b'?' | b'[' | b'\\')
}

fn slash_from(bytes: &[u8], start: usize) -> Option<usize> {
    let mut index = start;
    while index < bytes.len() && bytes[index] != 0 {
        if bytes[index] == b'/' {
            return Some(index);
        }
        index += 1;
    }
    None
}

struct Matcher<'a> {
    pattern: &'a [u8],
    text: &'a [u8],
    flags: MatchFlags,
}

impl Matcher<'_> {
    fn fold(&self, byte: u8) -> u8 {
        if self.flags.casefold {
            byte.to_ascii_lowercase()
        } else {
            byte
        }
    }

    #[allow(clippy::too_many_lines)]
    fn run(&self, p_start: usize, t_start: usize, budget: &mut u32) -> Outcome {
        if *budget == 0 {
            return Outcome::AbortAll;
        }
        *budget -= 1;
        let pattern = self.pattern;
        let text = self.text;
        let mut p = p_start;
        let mut t = t_start;
        while at(pattern, p) != 0 {
            let mut p_ch = at(pattern, p);
            let mut t_ch = at(text, t);
            if t_ch == 0 && p_ch != b'*' {
                return Outcome::AbortAll;
            }
            t_ch = self.fold(t_ch);
            p_ch = self.fold(p_ch);
            match p_ch {
                b'\\' => {
                    p += 1;
                    if t_ch != at(pattern, p) {
                        return Outcome::NoMatch;
                    }
                }
                b'?' => {
                    if self.flags.pathname && t_ch == b'/' {
                        return Outcome::NoMatch;
                    }
                }
                b'*' => {
                    p += 1;
                    let match_slash = if at(pattern, p) == b'*' {
                        let prev_is_boundary = p < p_start + 2 || pattern[p - 2] == b'/';
                        while at(pattern, p) == b'*' {
                            p += 1;
                        }
                        let next = at(pattern, p);
                        if prev_is_boundary
                            && (next == 0 || next == b'/' || (next == b'\\' && at(pattern, p + 1) == b'/'))
                        {
                            if next == b'/' && self.run(p + 1, t, budget) == Outcome::Match {
                                return Outcome::Match;
                            }
                            true
                        } else {
                            !self.flags.pathname
                        }
                    } else {
                        !self.flags.pathname
                    };

                    let next = at(pattern, p);
                    if next == 0 {
                        if !match_slash && slash_from(text, t).is_some() {
                            return Outcome::NoMatch;
                        }
                        return Outcome::Match;
                    } else if !match_slash && next == b'/' {
                        let Some(slash) = slash_from(text, t) else {
                            return Outcome::NoMatch;
                        };
                        t = slash + 1;
                        p += 1;
                        continue;
                    }

                    loop {
                        if t_ch == 0 {
                            break;
                        }
                        if !is_glob_special(at(pattern, p)) {
                            let literal = self.fold(at(pattern, p));
                            loop {
                                t_ch = at(text, t);
                                if t_ch == 0 || (!match_slash && t_ch == b'/') {
                                    break;
                                }
                                t_ch = self.fold(t_ch);
                                if t_ch == literal {
                                    break;
                                }
                                t += 1;
                            }
                            if t_ch != literal {
                                return if match_slash {
                                    Outcome::AbortAll
                                } else {
                                    Outcome::AbortToStarstar
                                };
                            }
                        }
                        let matched = self.run(p, t, budget);
                        if matched != Outcome::NoMatch {
                            if !match_slash || matched != Outcome::AbortToStarstar {
                                return matched;
                            }
                        } else if !match_slash && t_ch == b'/' {
                            return Outcome::AbortToStarstar;
                        }
                        t += 1;
                        t_ch = at(text, t);
                    }
                    return Outcome::AbortAll;
                }
                b'[' => {
                    p += 1;
                    p_ch = at(pattern, p);
                    if p_ch == b'^' {
                        p_ch = b'!';
                    }
                    let negated = p_ch == b'!';
                    if negated {
                        p += 1;
                        p_ch = at(pattern, p);
                    }
                    let mut prev_ch: u8 = 0;
                    let mut matched = false;
                    loop {
                        if p_ch == 0 {
                            return Outcome::AbortAll;
                        }
                        if p_ch == b'\\' {
                            p += 1;
                            p_ch = at(pattern, p);
                            if p_ch == 0 {
                                return Outcome::AbortAll;
                            }
                            if t_ch == p_ch {
                                matched = true;
                            }
                        } else if p_ch == b'-' && prev_ch != 0 && at(pattern, p + 1) != 0 && at(pattern, p + 1) != b']'
                        {
                            p += 1;
                            p_ch = at(pattern, p);
                            if p_ch == b'\\' {
                                p += 1;
                                p_ch = at(pattern, p);
                                if p_ch == 0 {
                                    return Outcome::AbortAll;
                                }
                            }
                            if t_ch <= p_ch && t_ch >= prev_ch {
                                matched = true;
                            } else if self.flags.casefold && t_ch.is_ascii_lowercase() {
                                let upper = t_ch.to_ascii_uppercase();
                                if upper <= p_ch && upper >= prev_ch {
                                    matched = true;
                                }
                            }
                            p_ch = 0;
                        } else if p_ch == b'[' && at(pattern, p + 1) == b':' {
                            p += 2;
                            let class_start = p;
                            while at(pattern, p) != 0 && at(pattern, p) != b']' {
                                p += 1;
                            }
                            p_ch = at(pattern, p);
                            if p_ch == 0 {
                                return Outcome::AbortAll;
                            }
                            if p < class_start + 1 || pattern[p - 1] != b':' {
                                p = class_start - 2;
                                p_ch = b'[';
                                if t_ch == p_ch {
                                    matched = true;
                                }
                            } else {
                                let class = &pattern[class_start..p - 1];
                                let Some(in_class) = class_matches(class, t_ch, self.flags.casefold) else {
                                    return Outcome::AbortAll;
                                };
                                if in_class {
                                    matched = true;
                                }
                                p_ch = 0;
                            }
                        } else if t_ch == p_ch {
                            matched = true;
                        }
                        prev_ch = p_ch;
                        p += 1;
                        p_ch = at(pattern, p);
                        if p_ch == b']' {
                            break;
                        }
                    }
                    if matched == negated || (self.flags.pathname && t_ch == b'/') {
                        return Outcome::NoMatch;
                    }
                }
                _ => {
                    if t_ch != p_ch {
                        return Outcome::NoMatch;
                    }
                }
            }
            t += 1;
            p += 1;
        }
        if at(text, t) == 0 {
            Outcome::Match
        } else {
            Outcome::NoMatch
        }
    }
}

/// Whether `byte` belongs to the POSIX class, or `None` for an unknown class
/// name, which git treats as a malformed pattern.
fn class_matches(class: &[u8], byte: u8, casefold: bool) -> Option<bool> {
    Some(match class {
        b"alnum" => byte.is_ascii_alphanumeric(),
        b"alpha" => byte.is_ascii_alphabetic(),
        b"blank" => byte == b' ' || byte == b'\t',
        b"cntrl" => byte < 0x20 || byte == 0x7f,
        b"digit" => byte.is_ascii_digit(),
        b"graph" => byte > 0x20 && byte < 0x7f,
        b"lower" => byte.is_ascii_lowercase(),
        b"print" => (0x20..0x7f).contains(&byte),
        b"punct" => byte > 0x20 && byte < 0x7f && !byte.is_ascii_alphanumeric(),
        b"space" => matches!(byte, b' ' | b'\t' | b'\n' | b'\r'),
        b"upper" => byte.is_ascii_uppercase() || (casefold && byte.is_ascii_lowercase()),
        b"xdigit" => byte.is_ascii_hexdigit(),
        _ => return None,
    })
}

#[cfg(test)]
mod tests;
