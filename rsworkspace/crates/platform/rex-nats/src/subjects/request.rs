//! Request subject: host, principal, optional target, service, and method.

use std::fmt;

use trogon_identity_types::SubjectPrincipal;

use super::{
    AdapterMethod, BlockKey, HOST_ROOT, HostAlias, MAX_SUBJECT_TOKENS, REQUESTS_ROOT, SERVICE_NAME, SUBJECT_PREFIX,
    SUBJECT_VERSION, SessionKey, SubjectError, SubjectTarget, TargetKind, WindowKey,
};

/// A concrete request subject.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RequestSubject {
    host: HostAlias,
    principal: SubjectPrincipal,
    target: SubjectTarget,
    method: AdapterMethod,
}

impl RequestSubject {
    pub fn new(
        host: HostAlias,
        principal: SubjectPrincipal,
        target: SubjectTarget,
        method: AdapterMethod,
    ) -> Result<Self, SubjectError> {
        if !method.target_kind().permits(&target) {
            return Err(SubjectError::TargetNotAllowed {
                method,
                target: target.kind(),
            });
        }
        Ok(Self {
            host,
            principal,
            target,
            method,
        })
    }

    /// Parses a delivered request subject. The principal is derived from the
    /// `{kind}.{id}` tokens here, per ADR 0082, and the target is extracted
    /// before any payload is decoded.
    pub fn parse(subject: &str) -> Result<Self, SubjectError> {
        if subject.is_empty() {
            return Err(SubjectError::Empty);
        }
        let tokens: Vec<&str> = subject.split('.').collect();
        if tokens.len() < 8 {
            return Err(SubjectError::TooFewTokens { count: tokens.len() });
        }
        if tokens.len() > MAX_SUBJECT_TOKENS {
            return Err(SubjectError::TooManyTokens { count: tokens.len() });
        }
        expect(&tokens, 0, SUBJECT_PREFIX)?;
        expect(&tokens, 1, SUBJECT_VERSION)?;
        expect(&tokens, 2, HOST_ROOT)?;
        let host = HostAlias::new(tokens[3])?;
        expect(&tokens, 4, REQUESTS_ROOT)?;
        let principal = SubjectPrincipal::from_tokens(tokens[5], tokens[6])?;

        let (target, method_name) = match &tokens[7..] {
            [service, method] if *service == SERVICE_NAME => (SubjectTarget::Host, *method),
            [kind, key, service, method] if *kind == "session" && *service == SERVICE_NAME => {
                (SubjectTarget::Session(SessionKey::new(key)?), *method)
            }
            [kind, key, service, method] if *kind == "window" && *service == SERVICE_NAME => {
                (SubjectTarget::Window(WindowKey::new(key)?), *method)
            }
            [kind, key, service, method] if *kind == "block" && *service == SERVICE_NAME => {
                (SubjectTarget::Block(BlockKey::new(key)?), *method)
            }
            _ => {
                return Err(SubjectError::UnexpectedToken {
                    position: 7,
                    expected: "RexAdapter or a session/window/block target",
                    actual: tokens[7..].join("."),
                });
            }
        };

        let method = AdapterMethod::parse(method_name)?;
        if !method.target_kind().permits(&target) {
            return Err(SubjectError::TargetNotAllowed {
                method,
                target: target.kind(),
            });
        }

        Ok(Self {
            host,
            principal,
            target,
            method,
        })
    }

    pub const fn host(&self) -> &HostAlias {
        &self.host
    }

    pub const fn principal(&self) -> &SubjectPrincipal {
        &self.principal
    }

    pub const fn target(&self) -> &SubjectTarget {
        &self.target
    }

    pub const fn method(&self) -> AdapterMethod {
        self.method
    }
}

impl fmt::Display for RequestSubject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{SUBJECT_PREFIX}.{SUBJECT_VERSION}.{HOST_ROOT}.{}.{REQUESTS_ROOT}.{}",
            self.host, self.principal
        )?;
        match &self.target {
            SubjectTarget::Host => {}
            SubjectTarget::Session(key) => write!(f, ".session.{key}")?,
            SubjectTarget::Window(key) => write!(f, ".window.{key}")?,
            SubjectTarget::Block(key) => write!(f, ".block.{key}")?,
        }
        write!(f, ".{SERVICE_NAME}.{}", self.method)
    }
}

impl AdapterMethod {
    /// NATS micro subscription patterns for this method on one host. The
    /// service name and method stay literal; only principal and target are
    /// wildcarded.
    pub fn subscription_patterns(self, host: &HostAlias) -> Vec<String> {
        let base = format!("{SUBJECT_PREFIX}.{SUBJECT_VERSION}.{HOST_ROOT}.{host}.{REQUESTS_ROOT}.*.*.");
        match self.target_kind() {
            TargetKind::Host => vec![format!("{base}{SERVICE_NAME}.{self}")],
            TargetKind::HostOrSession => vec![
                format!("{base}{SERVICE_NAME}.{self}"),
                format!("{base}session.*.{SERVICE_NAME}.{self}"),
            ],
            TargetKind::Session => vec![format!("{base}session.*.{SERVICE_NAME}.{self}")],
            TargetKind::Window => vec![format!("{base}window.*.{SERVICE_NAME}.{self}")],
            TargetKind::Block => vec![format!("{base}block.*.{SERVICE_NAME}.{self}")],
        }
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
