use super::*;

#[test]
fn a_gateway_json_fetch_carries_the_status_it_failed_on() {
    assert_eq!(failed_gateway_json_status(HttpStatus::new(200)), None);
    for code in [401, 429, 503] {
        assert_eq!(
            failed_gateway_json_status(HttpStatus::new(code)),
            Some(HttpStatus::new(code)),
        );
    }
}

fn reset_header(name: &str, value: &str) -> BTreeMap<String, String> {
    BTreeMap::from([(name.to_owned(), value.to_owned())])
}

fn at(seconds: u64, millis: u64) -> std::time::SystemTime {
    std::time::UNIX_EPOCH + Duration::from_secs(seconds) + Duration::from_millis(millis)
}

#[test]
fn a_rate_limit_reset_in_epoch_seconds_is_the_time_left() {
    let headers = reset_header("x-ratelimit-reset", "1800000090");
    assert_eq!(
        rate_limit_reset_wait(&headers, at(1_800_000_000, 0)),
        Some(Duration::from_secs(90))
    );
}

#[test]
fn a_rate_limit_reset_in_epoch_millis_rounds_up_to_whole_seconds() {
    let headers = reset_header("X-RateLimit-Reset", "1800000090500");
    assert_eq!(
        rate_limit_reset_wait(&headers, at(1_800_000_000, 0)),
        Some(Duration::from_secs(91))
    );
}

#[test]
fn a_rate_limit_reset_already_past_is_no_hint() {
    let headers = reset_header("x-ratelimit-reset", "1800000000000");
    assert_eq!(rate_limit_reset_wait(&headers, at(1_800_000_000, 0)), None);
    assert_eq!(rate_limit_reset_wait(&headers, at(1_800_000_001, 0)), None);
}

#[test]
fn a_rate_limit_reset_that_is_not_a_number_is_no_hint() {
    let headers = reset_header("x-ratelimit-reset", "tomorrow");
    assert_eq!(rate_limit_reset_wait(&headers, at(0, 0)), None);
}

fn dropped() -> HttpError {
    HttpError::Transport {
        message: "connection reset by peer".to_owned(),
        possibly_delivered: false,
    }
}

fn refused() -> HttpError {
    HttpError::InvalidRequest("unsupported uri scheme".to_owned())
}

fn unreachable() -> HttpError {
    HttpError::Transport {
        message: "connection refused".to_owned(),
        possibly_delivered: false,
    }
}

fn failed(snapshot: SetupSnapshot) -> HttpError {
    match decide_setup(snapshot) {
        SetupAction::Fail(error) => error,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn ladder(outcome: SetupOutcome) -> SetupSnapshot {
    SetupSnapshot {
        attempt: 1,
        attempt_limit: 3,
        now: Duration::from_millis(10),
        deadline: Duration::from_millis(30_000),
        cancelled: false,
        delivery: Delivery::DefinitelyUnsent,
        outcome,
    }
}

#[test]
fn a_withdrawn_request_reports_withdrawal_rather_than_what_broke() {
    let interruption = connected_failure(true, true, dropped());

    assert!(matches!(interruption, Interruption::Cancelled));
}

#[test]
fn a_machine_that_slept_reports_the_sleep_rather_than_what_broke() {
    let interruption = connected_failure(false, true, dropped());

    assert!(matches!(interruption, Interruption::SystemResumed));
}

#[test]
fn a_transport_that_broke_on_its_own_reports_itself() {
    let interruption = connected_failure(false, false, dropped());

    assert!(matches!(interruption, Interruption::Transport(_)));
}

#[test]
fn a_connection_that_went_away_is_told_apart_from_one_that_ran_late() {
    assert!(is_connection_broken(&dropped()));
    assert!(!is_connection_broken(&HttpError::Timeout));
    assert!(!is_connection_broken(&refused()));
}

#[test]
fn running_late_is_still_the_network_being_interrupted() {
    assert!(is_network_interruption(&dropped()));
    assert!(is_network_interruption(&HttpError::Timeout));
}

#[test]
fn a_request_trogonai_got_wrong_is_not_the_network_being_interrupted() {
    assert!(!is_network_interruption(&refused()));
    assert!(!is_network_interruption(&HttpError::Cancelled));
}

#[test]
fn an_interrupted_request_is_evidence_about_the_network() {
    let evidence = network_failure_evidence(&Interruption::Transport(dropped()), Delivery::PossiblySent)
        .expect("a broken connection is evidence");

    assert_eq!(evidence.cause, NetworkFailureCause::TransportInterrupted);
    assert_eq!(evidence.delivery, Delivery::PossiblySent);
}

#[test]
fn a_machine_waking_is_evidence_of_its_own_kind() {
    let evidence = network_failure_evidence(&Interruption::SystemResumed, Delivery::DefinitelyUnsent)
        .expect("a sleeping machine is evidence");

    assert_eq!(evidence.cause, NetworkFailureCause::SystemResumed);
    assert_eq!(evidence.delivery, Delivery::DefinitelyUnsent);
}

#[test]
fn how_far_the_request_got_is_carried_through_untouched() {
    for delivery in [Delivery::DefinitelyUnsent, Delivery::PossiblySent] {
        let evidence = network_failure_evidence(&Interruption::Transport(dropped()), delivery).unwrap();

        assert_eq!(evidence.delivery, delivery);
    }
}

#[test]
fn a_withdrawal_is_not_evidence_about_anybodys_network() {
    assert!(network_failure_evidence(&Interruption::Cancelled, Delivery::DefinitelyUnsent).is_none());
}

#[test]
fn a_request_the_host_refused_is_not_evidence_about_anybodys_network() {
    assert!(network_failure_evidence(&Interruption::Transport(refused()), Delivery::PossiblySent).is_none());
}

#[test]
fn a_stream_that_went_silent_is_evidence_of_a_stall() {
    let evidence = network_failure_evidence(&Interruption::StreamStalled, Delivery::PossiblySent)
        .expect("a stalled stream is evidence");

    assert_eq!(evidence.cause, NetworkFailureCause::StreamStalled);
}

#[test]
fn a_path_that_never_reached_a_server_is_connectivity_lost() {
    let evidence = network_failure_evidence(&Interruption::Transport(unreachable()), Delivery::DefinitelyUnsent)
        .expect("an unreachable host is evidence");

    assert_eq!(evidence.cause, NetworkFailureCause::ConnectivityLost);
}

#[test]
fn a_reset_mid_stream_is_still_transport_interrupted() {
    let evidence = network_failure_evidence(&Interruption::Transport(dropped()), Delivery::PossiblySent)
        .expect("a reset connection is evidence");

    assert_eq!(evidence.cause, NetworkFailureCause::TransportInterrupted);
}

#[test]
fn every_agent_stream_gets_ten_minutes_of_stall_patience() {
    assert_eq!(AGENT_STREAM_STALL_TIMEOUT, Duration::from_secs(600));
}

#[test]
fn the_setup_budget_is_the_one_the_contract_ships() {
    assert_eq!(SetupTiming::default().timeout, Duration::from_secs(30));
}

#[test]
fn a_ladder_that_starts_late_still_gets_its_whole_budget() {
    let epoch = SetupEpoch::starting_at(Duration::from_secs(5), SetupTiming::default());

    assert_eq!(epoch.deadline, Duration::from_secs(35));
}

#[test]
fn withdrawal_absorbs_every_other_answer() {
    for outcome in [SetupOutcome::Succeeded, SetupOutcome::Failed(dropped())] {
        let action = decide_setup(SetupSnapshot {
            cancelled: true,
            ..ladder(outcome)
        });

        assert!(matches!(action, SetupAction::Cancelled));
    }
}

#[test]
fn a_connection_that_opened_is_the_end_of_the_ladder() {
    assert!(matches!(
        decide_setup(ladder(SetupOutcome::Succeeded)),
        SetupAction::Succeed
    ));
}

#[test]
fn a_broken_connection_with_attempts_left_is_reopened() {
    assert!(matches!(
        decide_setup(ladder(SetupOutcome::Failed(dropped()))),
        SetupAction::Retry
    ));
}

#[test]
fn the_last_attempt_is_the_last_attempt() {
    let action = decide_setup(SetupSnapshot {
        attempt: 3,
        ..ladder(SetupOutcome::Failed(dropped()))
    });

    assert!(matches!(action, SetupAction::Fail(_)));
}

#[test]
fn a_request_that_may_have_been_served_is_never_sent_twice() {
    let action = decide_setup(SetupSnapshot {
        delivery: Delivery::PossiblySent,
        ..ladder(SetupOutcome::Failed(dropped()))
    });

    assert!(matches!(action, SetupAction::Fail(_)));
}

#[test]
fn a_failure_reopening_cannot_fix_is_not_reopened() {
    let action = decide_setup(ladder(SetupOutcome::Failed(refused())));

    assert!(matches!(action, SetupAction::Fail(_)));
}

#[test]
fn a_ladder_out_of_time_reports_the_time_rather_than_the_failure() {
    let error = failed(SetupSnapshot {
        now: Duration::from_millis(30_000),
        ..ladder(SetupOutcome::Failed(dropped()))
    });

    assert!(matches!(error, HttpError::Timeout));
}

fn headers(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

#[test]
fn a_rate_limit_and_a_gateway_having_a_bad_moment_are_worth_asking_again() {
    for code in [429, 500, 502, 503, 504] {
        assert!(is_retryable_status(HttpStatus::new(code)), "{code}");
    }
}

#[test]
fn a_refusal_about_the_request_is_not_worth_asking_again() {
    for code in [400, 401, 403, 404, 422] {
        assert!(!is_retryable_status(HttpStatus::new(code)), "{code}");
    }
}

#[test]
fn what_the_gateway_asked_for_wins_over_what_trogonai_would_have_chosen() {
    let asked = headers(&[("Retry-After", "2")]);

    assert_eq!(retry_delay_for_response(&asked, 0), Duration::from_secs(2));
}

#[test]
fn a_wait_longer_than_trogonai_will_take_is_shortened_rather_than_dropped() {
    let asked = headers(&[("retry-after", "999")]);

    assert_eq!(retry_after_seconds("999"), Some(999));
    assert_eq!(retry_delay_for_response(&asked, 0), RETRY_AFTER_MAX);
}

#[test]
fn a_wait_nobody_can_read_falls_back_to_trogonais_own_pacing() {
    let unreadable = headers(&[("retry-after", "later")]);

    assert_eq!(retry_delay_for_response(&unreadable, 1), RETRY_BASE_DELAY * 2);
}

#[test]
fn the_first_wait_is_a_wait_rather_than_nothing() {
    assert_eq!(retry_backoff_delay(0), RETRY_BASE_DELAY);
    assert_eq!(retry_backoff_delay(2), RETRY_BASE_DELAY * 3);
}

#[test]
fn a_header_asking_for_more_than_the_counter_holds_still_asks_for_a_wait() {
    assert_eq!(retry_after_seconds("99999999999999999999999"), Some(u64::MAX));
}

#[test]
fn a_header_asking_for_nothing_readable_asks_for_nothing() {
    assert_eq!(retry_after_seconds(""), None);
    assert_eq!(retry_after_seconds("   "), None);
    assert_eq!(retry_after_seconds("soon"), None);
    assert_eq!(retry_after_seconds("-1"), None);
    assert_eq!(retry_after_seconds(" 30 \t"), Some(30));
}

#[test]
fn a_header_is_found_however_the_host_spelled_its_name() {
    let mixed = headers(&[("Retry-After", "7")]);

    assert_eq!(header_value(&mixed, "retry-after"), Some("7"));
    assert_eq!(header_value(&mixed, "content-type"), None);
}

#[test]
fn the_model_the_gateway_used_is_read_with_its_surrounding_space_removed() {
    let answered = headers(&[
        ("content-type", "text/event-stream"),
        ("x-vercel-ai-gateway-model", "anthropic/claude-opus-4.7 "),
    ]);

    let found = find_resolved_model_header(&answered).expect("the gateway named a model");

    assert_eq!(found.name, "x-vercel-ai-gateway-model");
    assert_eq!(found.value, "anthropic/claude-opus-4.7");
}

#[test]
fn every_name_the_gateway_has_used_for_this_still_answers() {
    for name in [
        "x-vercel-ai-gateway-model",
        "x-vercel-ai-gateway-model-id",
        "x-ai-gateway-model",
        "ai-gateway-model",
        "ai-language-model-id",
    ] {
        assert!(is_resolved_model_header_name(name), "{name}");
        assert!(is_resolved_model_header_name(&name.to_uppercase()), "{name}");
    }
}

#[test]
fn a_response_that_names_no_model_is_not_made_to_name_one() {
    let quiet = headers(&[("content-type", "text/event-stream"), ("x-vercel-id", "sfo1::abc")]);

    assert!(find_resolved_model_header(&quiet).is_none());
}

#[test]
fn two_clocks_that_kept_pace_saw_no_sleep() {
    let before = ClockSample {
        awake: Duration::from_micros(1),
        boot: Duration::from_micros(10),
    };
    let after = ClockSample {
        awake: before.awake + Duration::from_millis(10),
        boot: before.boot + Duration::from_millis(10),
    };

    assert!(!suspend_gap_detected(before, after));
}

#[test]
fn drifting_exactly_as_far_as_allowed_is_still_not_a_sleep() {
    let before = ClockSample {
        awake: Duration::from_micros(1),
        boot: Duration::from_micros(10),
    };
    let after = ClockSample {
        awake: before.awake + Duration::from_millis(10),
        boot: before.boot + Duration::from_millis(10) + SUSPEND_GAP_TOLERANCE,
    };

    assert!(!suspend_gap_detected(before, after));
}

#[test]
fn a_boot_clock_that_ran_further_than_allowed_is_a_sleep() {
    let before = ClockSample {
        awake: Duration::from_micros(1),
        boot: Duration::from_micros(10),
    };
    let after = ClockSample {
        awake: before.awake + Duration::from_millis(10),
        boot: before.boot + Duration::from_millis(10) + SUSPEND_GAP_TOLERANCE + Duration::from_nanos(1),
    };

    assert!(suspend_gap_detected(before, after));
}

#[test]
fn a_clock_that_went_backwards_is_no_evidence_of_anything() {
    let before = ClockSample {
        awake: Duration::from_secs(10),
        boot: Duration::from_secs(10),
    };

    assert!(!suspend_gap_detected(
        before,
        ClockSample {
            awake: Duration::from_secs(9),
            boot: Duration::from_secs(30),
        }
    ));
    assert!(!suspend_gap_detected(
        before,
        ClockSample {
            awake: Duration::from_secs(11),
            boot: Duration::from_secs(9),
        }
    ));
}

#[test]
fn the_budget_runs_out_on_the_deadline_rather_than_after_it() {
    let action = decide_setup(SetupSnapshot {
        now: Duration::from_millis(29_999),
        ..ladder(SetupOutcome::Failed(dropped()))
    });

    assert!(matches!(action, SetupAction::Retry));
}

#[test]
fn a_transport_that_reports_cancellation_ends_the_ladder_as_cancelled() {
    for now in [Duration::from_millis(10), Duration::from_millis(30_000)] {
        let action = decide_setup(SetupSnapshot {
            now,
            ..ladder(SetupOutcome::Failed(HttpError::Cancelled))
        });
        assert!(matches!(action, SetupAction::Cancelled), "{action:?}");
    }
}

#[test]
fn a_failure_that_says_it_was_served_is_not_reopened() {
    let served = HttpError::Transport {
        message: "connection reset by peer".to_owned(),
        possibly_delivered: true,
    };
    let action = decide_setup(ladder(SetupOutcome::Failed(served)));
    assert!(matches!(action, SetupAction::Fail(_)), "{action:?}");
}

#[test]
fn the_default_ladder_spends_a_bounded_number_of_attempts() {
    let mut attempt = 1;
    while let SetupAction::Retry = decide_setup(SetupSnapshot {
        attempt,
        attempt_limit: DEFAULT_ATTEMPT_LIMIT,
        ..ladder(SetupOutcome::Failed(unreachable()))
    }) {
        attempt += 1;
        assert!(attempt <= DEFAULT_ATTEMPT_LIMIT);
    }
    assert_eq!(attempt, DEFAULT_ATTEMPT_LIMIT);
}

#[test]
fn a_failure_after_output_cannot_claim_the_request_never_left() {
    let after = failure_after_output(NetworkFailure {
        cause: NetworkFailureCause::ConnectivityLost,
        delivery: Delivery::DefinitelyUnsent,
    });
    assert_eq!(after.cause, NetworkFailureCause::TransportInterrupted);
    assert_eq!(after.delivery, Delivery::PossiblySent);
    for cause in [
        NetworkFailureCause::TransportInterrupted,
        NetworkFailureCause::SystemResumed,
        NetworkFailureCause::StreamStalled,
    ] {
        let after = failure_after_output(NetworkFailure {
            cause,
            delivery: Delivery::DefinitelyUnsent,
        });
        assert_eq!(after.cause, cause);
        assert!(!after.is_retry_safe());
    }
}
