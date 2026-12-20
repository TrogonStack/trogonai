use super::*;

fn option(id: &str) -> PermissionOption {
    PermissionOption::new(
        id.to_owned(),
        id.to_owned(),
        agent_client_protocol::v1::schema::PermissionOptionKind::AllowOnce,
    )
}

fn identity(epoch: u64, session: &str, tool_call: &str) -> PermissionIdentity {
    PermissionIdentity {
        epoch,
        session: session.to_owned(),
        tool_call: tool_call.to_owned(),
    }
}

#[tokio::test]
async fn exact_identity_and_one_shot_settlement() {
    let broker = std::sync::Arc::new(PermissionBroker::new(Duration::from_secs(1)));
    let request = identity(4, "session", "call");
    let wait_broker = broker.clone();
    let wait_identity = request.clone();
    let wait = tokio::spawn(async move {
        wait_broker
            .request(wait_identity, vec![option("allow"), option("deny")])
            .await
    });
    tokio::task::yield_now().await;
    assert_eq!(
        broker.respond(
            &identity(3, "session", "call"),
            PermissionChoice {
                option_id: "allow".into(),
                cancelled: false
            }
        ),
        Err(PermissionError::Stale)
    );
    broker
        .respond(
            &request,
            PermissionChoice {
                option_id: "allow".into(),
                cancelled: false,
            },
        )
        .unwrap();
    assert_eq!(wait.await.unwrap().unwrap().option_id, "allow");
    assert_eq!(
        broker.respond(
            &request,
            PermissionChoice {
                option_id: "deny".into(),
                cancelled: false
            }
        ),
        Err(PermissionError::Stale)
    );
}

#[tokio::test]
async fn invalid_options_and_replacement_are_rejected() {
    let broker = std::sync::Arc::new(PermissionBroker::new(Duration::from_secs(1)));
    let first = identity(1, "s", "a");
    let wait_broker = broker.clone();
    let wait_identity = first.clone();
    let wait = tokio::spawn(async move { wait_broker.request(wait_identity, vec![option("allow")]).await });
    tokio::task::yield_now().await;
    assert_eq!(
        broker.request(identity(1, "s", "b"), vec![option("deny")]).await,
        Err(PermissionError::Replaced)
    );
    assert_eq!(
        broker.respond(
            &first,
            PermissionChoice {
                option_id: "other".into(),
                cancelled: false
            }
        ),
        Err(PermissionError::InvalidOption)
    );
    broker
        .respond(
            &first,
            PermissionChoice {
                option_id: String::new(),
                cancelled: true,
            },
        )
        .unwrap();
    assert!(wait.await.unwrap().unwrap().cancelled);
}

#[tokio::test]
async fn timeout_and_cancellation_settle_without_a_response() {
    let broker = PermissionBroker::new(Duration::from_millis(1));
    assert_eq!(
        broker.request(identity(1, "s", "a"), vec![option("allow")]).await,
        Err(PermissionError::TimedOut)
    );

    let broker = std::sync::Arc::new(PermissionBroker::new(Duration::from_secs(1)));
    let cancel_broker = broker.clone();
    let cancel = tokio::spawn(async move {
        cancel_broker
            .request(identity(1, "s", "a"), vec![option("allow")])
            .await
    });
    tokio::task::yield_now().await;
    broker.cancel();
    assert_eq!(cancel.await.unwrap(), Err(PermissionError::Cancelled));

    let identity = identity(2, "s", "b");
    let next_broker = broker.clone();
    let next_identity = identity.clone();
    let next = tokio::spawn(async move { next_broker.request(next_identity, vec![option("allow")]).await });
    tokio::task::yield_now().await;
    broker
        .respond(
            &identity,
            PermissionChoice {
                option_id: "allow".into(),
                cancelled: false,
            },
        )
        .unwrap();
    assert_eq!(next.await.unwrap().unwrap().option_id, "allow");
}

#[tokio::test]
async fn dropped_waiter_releases_its_slot_and_cancellation_cannot_select_an_option() {
    let broker = PermissionBroker::new(Duration::from_secs(5));
    let first = identity(4, "session", "first");
    let mut abandoned = Box::pin(broker.request(first.clone(), vec![option("allow")]));
    tokio::select! {
        biased;
        result = &mut abandoned => panic!("unexpected early answer: {result:?}"),
        () = std::future::ready(()) => {}
    }
    drop(abandoned);
    let second = identity(4, "session", "second");
    let request = broker.request(second.clone(), vec![option("allow")]);
    let review = async {
        tokio::task::yield_now().await;
        let allow = PermissionChoice {
            option_id: "allow".into(),
            cancelled: false,
        };
        assert_eq!(broker.respond(&first, allow.clone()), Err(PermissionError::Stale));
        assert_eq!(
            broker.respond(
                &second,
                PermissionChoice {
                    cancelled: true,
                    ..allow.clone()
                }
            ),
            Err(PermissionError::InvalidOption)
        );
        broker.respond(&second, allow).unwrap();
    };
    let (result, ()) = tokio::join!(request, review);
    assert_eq!(result.unwrap().option_id, "allow");
}
