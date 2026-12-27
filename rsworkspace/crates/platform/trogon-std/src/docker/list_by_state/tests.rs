use std::sync::Mutex;

use bollard::models::ContainerStateStatusEnum;

use super::*;

fn answered(status_code: u16, message: &str) -> Error {
    Error::DockerResponseServerError {
        status_code,
        message: message.to_owned(),
    }
}

fn unknown_state(state: &str) -> Error {
    let message = serde_json::from_str::<ContainerStateStatusEnum>(&format!("\"{state}\""))
        .expect_err("bollard does not know this state")
        .to_string();
    Error::JsonDataError { message, column: 0 }
}

fn summary(id: &str) -> ContainerSummary {
    ContainerSummary {
        id: Some(id.to_owned()),
        ..Default::default()
    }
}

/// The status filter one listing asked for.
fn requested_statuses(options: &Option<ListContainersOptions>) -> Vec<String> {
    options
        .as_ref()
        .and_then(|options| options.filters.as_ref())
        .and_then(|filters| filters.get("status"))
        .cloned()
        .unwrap_or_default()
}

#[tokio::test]
async fn a_listing_asks_for_each_state_on_its_own_and_merges_the_replies() {
    let asked = Mutex::new(Vec::new());
    let listed = list_by_state(&HashMap::new(), |options| {
        let statuses = requested_statuses(&options);
        asked.lock().unwrap().push(statuses.clone());
        async move {
            Ok(statuses
                .first()
                .map(|state| vec![summary(&format!("id-{state}"))])
                .unwrap_or_default())
        }
    })
    .await
    .expect("list");
    let asked = asked.into_inner().unwrap();
    assert_eq!(
        asked,
        LISTED_STATES
            .iter()
            .map(|state| vec![(*state).to_owned()])
            .collect::<Vec<_>>()
    );
    let ids: Vec<_> = listed.into_iter().filter_map(|container| container.id).collect();
    assert_eq!(
        ids,
        LISTED_STATES
            .iter()
            .map(|state| format!("id-{state}"))
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn a_container_stuck_in_removing_is_never_listed() {
    // Like rootless Podman: a container in `removing` with no store entry fails every listing that includes it.
    let list = |options: Option<ListContainersOptions>| async move {
        let statuses = requested_statuses(&options);
        if statuses.iter().any(|state| state == "removing") || statuses.is_empty() {
            return Err(answered(
                500,
                r#"getting container from store "ghost": container not known"#,
            ));
        }
        Ok(if statuses.iter().any(|state| state == "running") {
            vec![summary("alive")]
        } else {
            vec![]
        })
    };
    let filters = HashMap::from([("label".to_owned(), vec!["owner=me".to_owned()])]);
    let listed = list_by_state(&filters, list).await.expect("list");
    let ids: Vec<_> = listed.into_iter().filter_map(|container| container.id).collect();
    assert_eq!(ids, ["alive"]);
}

#[tokio::test]
async fn a_refused_dead_state_is_skipped_but_another_refusal_fails_the_listing() {
    let podman = |options: Option<ListContainersOptions>| async move {
        let statuses = requested_statuses(&options);
        if statuses.iter().any(|state| state == "dead") {
            return Err(answered(500, "unknown container state: dead: invalid argument"));
        }
        Ok(vec![summary("alive")])
    };
    let listed = list_by_state(&HashMap::new(), podman).await.expect("list");
    assert_eq!(listed.len(), 1);

    let refused = |options: Option<ListContainersOptions>| async move {
        let statuses = requested_statuses(&options);
        if statuses.iter().any(|state| state == "exited") {
            return Err(answered(500, "list refused"));
        }
        Ok(vec![summary("alive")])
    };
    let error = list_by_state(&HashMap::new(), refused).await.expect_err("refusal");
    assert!(matches!(
        error,
        Error::DockerResponseServerError { status_code: 500, .. }
    ));
}

#[tokio::test]
async fn a_listing_completes_on_docker_which_has_no_stopping_state() {
    // Docker 28.5 and later name the accepted states; older releases stop after the filter.
    for refusal in [
        "invalid filter 'status=stopping': invalid value for state (stopping): must be one of created, running, \
         paused, restarting, removing, exited, dead",
        "invalid filter 'status=stopping'",
        "invalid value for state (stopping): must be one of created, running, paused, restarting, removing, exited, dead",
    ] {
        let docker = |options: Option<ListContainersOptions>| async move {
            match requested_statuses(&options).first().map(String::as_str) {
                Some("stopping") => Err(answered(400, refusal)),
                Some("dead") => Ok(vec![summary("dead")]),
                Some("running") => Ok(vec![summary("alive")]),
                _ => Ok(vec![]),
            }
        };
        let listed = list_by_state(&HashMap::new(), docker).await.expect("list");
        let ids: Vec<_> = listed.into_iter().filter_map(|container| container.id).collect();
        assert_eq!(ids, ["alive", "dead"]);
    }
}

#[tokio::test]
async fn a_listing_completes_on_docker_state_value_refusal_without_filter_prefix() {
    let docker = |options: Option<ListContainersOptions>| async move {
        match requested_statuses(&options).first().map(String::as_str) {
            Some("stopping") => Err(answered(
                400,
                "invalid value for state (stopping): must be one of created, running, paused, restarting, removing, exited, dead",
            )),
            Some("running") => Ok(vec![summary("alive")]),
            _ => Ok(vec![]),
        }
    };
    let listed = list_by_state(&HashMap::new(), docker).await.expect("list");
    let ids: Vec<_> = listed.into_iter().filter_map(|container| container.id).collect();
    assert_eq!(ids, ["alive"]);
}

#[tokio::test]
async fn a_container_podman_is_stopping_is_waited_for_and_not_skipped() {
    let asked = Mutex::new(0);
    let listed = list_by_state(&HashMap::new(), |options| {
        let reply = match requested_statuses(&options).first().map(String::as_str) {
            Some("dead") => Err(answered(500, "unknown container state: dead: invalid argument")),
            Some("stopping") => {
                let mut asked = asked.lock().unwrap();
                *asked += 1;
                if *asked == 1 {
                    Err(unknown_state("stopping"))
                } else {
                    Ok(vec![])
                }
            }
            _ => Ok(vec![]),
        };
        async move { reply }
    })
    .await
    .expect("list");
    assert!(listed.is_empty());
    assert_eq!(*asked.lock().unwrap(), 2);
}

#[tokio::test]
async fn a_refusal_of_a_state_every_engine_has_fails_the_listing() {
    let list = |options: Option<ListContainersOptions>| async move {
        match requested_statuses(&options).first().map(String::as_str) {
            Some("exited") => Err(answered(400, "invalid filter 'status=exited'")),
            _ => Ok(vec![]),
        }
    };
    let error = list_by_state(&HashMap::new(), list).await.expect_err("refusal");
    assert!(matches!(
        error,
        Error::DockerResponseServerError { status_code: 400, .. }
    ));
}

#[tokio::test]
async fn an_unrelated_dead_state_failure_is_not_suppressed() {
    let list = |options: Option<ListContainersOptions>| async move {
        if requested_statuses(&options).iter().any(|state| state == "dead") {
            return Err(answered(500, "daemon unavailable"));
        }
        Ok(vec![summary("alive")])
    };
    let error = list_by_state(&HashMap::new(), list).await.expect_err("daemon failure");
    assert!(
        matches!(error, Error::DockerResponseServerError { status_code: 500, message } if message == "daemon unavailable")
    );
}

#[tokio::test]
async fn a_state_bollard_cannot_decode_is_asked_again() {
    let asked = Mutex::new(0);
    let failed_once = Mutex::new(false);
    let listed = list_by_state(&HashMap::new(), |options| {
        let statuses = requested_statuses(&options);
        *asked.lock().unwrap() += 1;
        let fail_now = statuses.iter().any(|state| state == "running") && !*failed_once.lock().unwrap();
        if fail_now {
            *failed_once.lock().unwrap() = true;
        }
        async move {
            if fail_now {
                Err(unknown_state("stopping"))
            } else {
                Ok(vec![summary("alive")])
            }
        }
    })
    .await
    .expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(*asked.lock().unwrap(), LISTED_STATES.len() + 1);
}

#[tokio::test]
async fn a_container_that_moved_between_two_states_is_listed_once() {
    let listed = list_by_state(&HashMap::new(), |options| async move {
        let statuses = requested_statuses(&options);
        if statuses.iter().any(|state| state == "created" || state == "running") {
            Ok(vec![summary("moved")])
        } else {
            Ok(vec![])
        }
    })
    .await
    .expect("list");
    assert_eq!(listed.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_slow_listing_is_not_cut_off_by_the_settle_limit() {
    let listed = list_by_state(&HashMap::new(), |options| async move {
        if requested_statuses(&options).iter().any(|state| state == "running") {
            tokio::time::sleep(SETTLE_LIMIT + std::time::Duration::from_secs(1)).await;
        }
        Ok(vec![summary("alive")])
    })
    .await
    .expect("a loaded engine's listing should finish");
    let ids: Vec<_> = listed.into_iter().filter_map(|container| container.id).collect();
    assert_eq!(ids, ["alive"]);
}

#[tokio::test(start_paused = true)]
async fn a_listing_deadline_bounds_all_state_requests_together() {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let error = list_by_state_until(deadline, &HashMap::new(), |_options| async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        Ok(vec![summary("alive")])
    })
    .await
    .expect_err("the listing deadline should stop the third state request");
    assert!(
        matches!(&error, Error::IOError { err } if err.kind() == std::io::ErrorKind::TimedOut),
        "{error:?}"
    );
    assert_eq!(tokio::time::Instant::now(), deadline);
}

#[tokio::test(start_paused = true)]
async fn a_retry_is_not_started_after_the_settle_deadline_expires_during_its_pause() {
    let calls = Mutex::new(0usize);
    let error = list_by_state(&HashMap::new(), |_options| {
        let call = {
            let mut calls = calls.lock().unwrap();
            *calls += 1;
            *calls
        };
        async move {
            if call == 1 {
                tokio::time::sleep(SETTLE_LIMIT - Duration::from_millis(20)).await;
                Err(unknown_state("stopping"))
            } else {
                Ok(vec![summary("alive")])
            }
        }
    })
    .await
    .expect_err("the expired settle window must return the decode error instead of retrying");
    assert!(matches!(&error, Error::JsonDataError { .. }), "{error:?}");
    assert_eq!(*calls.lock().unwrap(), 1);
}

#[test]
fn the_listed_states_leave_out_removing_and_restarting() {
    for state in LISTED_STATES {
        assert_ne!(state, "removing");
        assert_ne!(state, "restarting");
    }
}
