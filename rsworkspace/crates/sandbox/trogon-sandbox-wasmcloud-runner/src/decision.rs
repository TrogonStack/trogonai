use crate::constants::RUN_PATH;
use crate::request_facts::RequestFacts;
use crate::token;

/// What to do with a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    NotFound,
    Forbidden,
    Conflict,
    Run,
}

impl Decision {
    pub fn status(self) -> u16 {
        match self {
            Self::NotFound => 404,
            Self::Forbidden => 403,
            Self::Conflict => 409,
            Self::Run => 200,
        }
    }
}

/// Order matters: route first, then the token (so an unauthenticated caller
/// learns nothing about instance state and cannot use up the single run), then
/// the once-per-instance rule.
pub fn decide(request: &RequestFacts<'_>, expected_token: Option<&[u8]>, already_served: bool) -> Decision {
    let path = request.path.split('?').next().unwrap_or_default();
    if !(request.is_post && path == RUN_PATH) {
        return Decision::NotFound;
    }
    if !token::authorized(expected_token, request.provided_token) {
        return Decision::Forbidden;
    }
    if already_served {
        return Decision::Conflict;
    }
    Decision::Run
}

#[cfg(test)]
mod tests;
