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
