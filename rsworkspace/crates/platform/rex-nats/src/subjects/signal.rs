//! Live-only signal subjects. Signals are hints and are never required for
//! projection correctness.

use std::fmt;

use super::{HOST_ROOT, HostAlias, MAX_SUBJECT_TOKENS, SIGNALS_ROOT, SUBJECT_PREFIX, SUBJECT_VERSION, SubjectError};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SignalKind {
    Heartbeat,
    ScreenInvalidated,
}

impl SignalKind {
    pub const ALL: [Self; 2] = [Self::Heartbeat, Self::ScreenInvalidated];

    pub const fn as_terminal(self) -> &'static str {
        match self {
            Self::Heartbeat => "heartbeat",
            Self::ScreenInvalidated => "screen_invalidated",
        }
    }

    pub fn parse(value: &str) -> Result<Self, SubjectError> {
        Self::ALL
            .into_iter()
            .find(|signal| signal.as_terminal() == value)
            .ok_or_else(|| SubjectError::UnknownSignal(value.to_owned()))
    }
}

impl fmt::Display for SignalKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_terminal())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SignalSubject {
    host: HostAlias,
    kind: SignalKind,
}

impl SignalSubject {
    pub const fn new(host: HostAlias, kind: SignalKind) -> Self {
        Self { host, kind }
    }

    pub fn parse(subject: &str) -> Result<Self, SubjectError> {
        if subject.is_empty() {
            return Err(SubjectError::Empty);
        }
        let tokens: Vec<&str> = subject.split('.').collect();
        if tokens.len() < 6 {
            return Err(SubjectError::TooFewTokens { count: tokens.len() });
        }
        if tokens.len() > MAX_SUBJECT_TOKENS {
            return Err(SubjectError::TooManyTokens { count: tokens.len() });
        }
        expect(&tokens, 0, SUBJECT_PREFIX)?;
        expect(&tokens, 1, SUBJECT_VERSION)?;
        expect(&tokens, 2, HOST_ROOT)?;
        let host = HostAlias::new(tokens[3])?;
        expect(&tokens, 4, SIGNALS_ROOT)?;
        if tokens.len() != 6 {
            return Err(SubjectError::UnexpectedToken {
                position: 6,
                expected: "end of signal subject",
                actual: tokens[6..].join("."),
            });
        }
        let kind = SignalKind::parse(tokens[5])?;
        Ok(Self { host, kind })
    }

    pub const fn host(&self) -> &HostAlias {
        &self.host
    }

    pub const fn kind(&self) -> SignalKind {
        self.kind
    }
}

impl fmt::Display for SignalSubject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{SUBJECT_PREFIX}.{SUBJECT_VERSION}.{HOST_ROOT}.{}.{SIGNALS_ROOT}.{}",
            self.host, self.kind
        )
    }
}

fn expect(tokens: &[&str], position: usize, expected: &'static str) -> Result<(), SubjectError> {
    let actual = tokens.get(position).copied().unwrap_or("");
    if actual == expected {
        Ok(())
    } else {
        Err(SubjectError::UnexpectedToken {
            position,
            expected,
            actual: actual.to_owned(),
        })
    }
}
