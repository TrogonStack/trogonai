use std::sync::{Arc, Mutex};

use super::*;

#[test]
fn commit_hands_the_identity_to_the_commit_callback() {
    let seen = Arc::new(Mutex::new(None));
    let token = Token::new(
        42,
        {
            let seen = Arc::clone(&seen);
            move |identity| {
                *seen.lock().expect("lock") = Some(identity);
                Ok(())
            }
        },
        |_| panic!("cancel must not run when commit does"),
    );

    token.commit().expect("commit succeeds");
    assert_eq!(*seen.lock().expect("lock"), Some(42));
}

#[test]
fn cancel_hands_the_identity_to_the_cancel_callback() {
    let seen = Arc::new(Mutex::new(None));
    let token = Token::new(7, |_| panic!("commit must not run when cancel does"), {
        let seen = Arc::clone(&seen);
        move |identity| *seen.lock().expect("lock") = Some(identity)
    });

    token.cancel();
    assert_eq!(*seen.lock().expect("lock"), Some(7));
}

#[test]
fn a_commit_refusal_reaches_the_caller() {
    let token = Token::new(
        1,
        |_| Err(CommitError::new("sink closed")),
        |_| panic!("cancel must not run when commit was asked"),
    );

    let error = token.commit().expect_err("the sink refused");
    assert_eq!(error.to_string(), "sink closed");
}
