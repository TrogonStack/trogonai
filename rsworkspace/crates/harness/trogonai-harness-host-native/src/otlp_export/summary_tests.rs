use super::*;

fn summary() -> ExportSummary {
    ExportSummary {
        finished: true,
        sends: 4,
        failed_sends: 0,
        records_dropped: 0,
        last_problem: None,
    }
}

#[test]
fn exporting_that_worked_says_nothing_at_exit() {
    assert_eq!(summary().trouble(), None);
}

#[test]
fn failed_sends_and_drops_are_counted_with_the_last_problem() {
    let troubled = ExportSummary {
        failed_sends: 2,
        records_dropped: 7,
        last_problem: Some(describe(&types::ExportError::Rejected(400))),
        ..summary()
    };

    assert_eq!(
        troubled.trouble().as_deref(),
        Some(
            "2 of 4 sends failed, 7 records dropped \
             (last: the collector refused it with HTTP 400)"
        )
    );
}

#[test]
fn a_final_send_cut_off_by_exit_is_reported() {
    let cut_off = ExportSummary {
        finished: false,
        ..summary()
    };

    assert_eq!(
        cut_off.trouble().as_deref(),
        Some("the last send did not finish before exit")
    );
}

#[test]
fn an_exporter_that_never_loaded_is_reported_by_its_problem() {
    let unloaded = ExportSummary {
        sends: 0,
        last_problem: Some("the OTLP exporter component could not be loaded: x".to_owned()),
        ..summary()
    };

    assert_eq!(
        unloaded.trouble().as_deref(),
        Some("the OTLP exporter component could not be loaded: x")
    );
}
