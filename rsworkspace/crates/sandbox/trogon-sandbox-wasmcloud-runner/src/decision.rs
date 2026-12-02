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
mod tests {
    use super::*;

    fn post<'a>(path: &'a str, token: Option<&'a [u8]>) -> RequestFacts<'a> {
        RequestFacts {
            is_post: true,
            path,
            provided_token: token,
        }
    }

    #[test]
    fn right_token_runs() {
        assert_eq!(decide(&post("/run", Some(b"t")), Some(b"t"), false), Decision::Run);
        assert_eq!(decide(&post("/run?x=1", Some(b"t")), Some(b"t"), false), Decision::Run);
    }

    #[test]
    fn bad_tokens_are_forbidden() {
        assert_eq!(
            decide(&post("/run", Some(b"x")), Some(b"t"), false),
            Decision::Forbidden
        );
        assert_eq!(decide(&post("/run", None), Some(b"t"), false), Decision::Forbidden);
        assert_eq!(decide(&post("/run", Some(b"t")), None, false), Decision::Forbidden);
        assert_eq!(decide(&post("/run", Some(b"")), Some(b""), false), Decision::Forbidden);
    }

    #[test]
    fn a_second_authorized_call_conflicts() {
        assert_eq!(decide(&post("/run", Some(b"t")), Some(b"t"), true), Decision::Conflict);
    }

    #[test]
    fn a_second_unauthorized_call_is_still_forbidden() {
        assert_eq!(decide(&post("/run", Some(b"x")), Some(b"t"), true), Decision::Forbidden);
    }

    #[test]
    fn everything_else_is_not_found() {
        let get = RequestFacts {
            is_post: false,
            path: "/run",
            provided_token: Some(b"t"),
        };
        assert_eq!(decide(&get, Some(b"t"), false), Decision::NotFound);
        assert_eq!(decide(&post("/", Some(b"t")), Some(b"t"), false), Decision::NotFound);
        assert_eq!(
            decide(&post("/run/", Some(b"t")), Some(b"t"), false),
            Decision::NotFound
        );
        assert_eq!(decide(&post("/other", None), None, true), Decision::NotFound);
    }

    #[test]
    fn statuses() {
        assert_eq!(Decision::NotFound.status(), 404);
        assert_eq!(Decision::Forbidden.status(), 403);
        assert_eq!(Decision::Conflict.status(), 409);
        assert_eq!(Decision::Run.status(), 200);
    }
}
