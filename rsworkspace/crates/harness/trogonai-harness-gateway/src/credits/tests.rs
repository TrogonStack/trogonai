use super::{Credits, CreditsReport, CreditsRequest, CreditsSnapshot, CreditsSource, NoCredits};
use async_trait::async_trait;
use trogonai_harness_types::{Credential, OutputFormat, TeamId};

#[test]
fn a_gateway_that_could_not_be_asked_says_so_instead_of_reporting_nothing() {
    let snapshot = CreditsSnapshot::failed("gateway unavailable");

    assert_eq!(
        snapshot.render(OutputFormat::Text),
        "[credits] error: gateway unavailable\n"
    );
    assert_eq!(
        snapshot.render(OutputFormat::Json),
        r#"{"kind":"credits","error":"gateway unavailable"}"#,
        "a balance of null would read as an account with nothing left on it"
    );
    assert_eq!(snapshot.render_interactive_body(), "gateway unavailable");
}

#[test]
fn what_the_gateway_named_is_printed_the_way_the_gateway_wrote_it() {
    let snapshot = CreditsSnapshot::reported(Credits {
        balance: Some("10"),
        used: Some("2"),
        plan: Some("pro"),
    });

    assert_eq!(
        snapshot.render_text(),
        "[credits] balance=10\n[credits] used=2\n[credits] plan=pro\n"
    );
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"credits","balance":"10","used":"2","plan":"pro"}"#
    );
    assert_eq!(snapshot.render_interactive_body(), "balance=10\nused=2\nplan=pro");
}

#[test]
fn a_gateway_that_named_only_some_of_it_is_not_padded_out_with_the_rest() {
    let snapshot = CreditsSnapshot::reported(Credits {
        balance: Some("10"),
        used: None,
        plan: Some("pro"),
    });

    assert_eq!(snapshot.render_text(), "[credits] balance=10\n[credits] plan=pro\n");
    assert_eq!(snapshot.render_interactive_body(), "balance=10\nplan=pro");
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"credits","balance":"10","used":null,"plan":"pro"}"#,
        "the key stays so a script does not have to tell absent from missing"
    );
}

#[test]
fn an_answer_trogonai_recognised_nothing_in_is_shown_rather_than_swallowed() {
    let snapshot = CreditsSnapshot::reported(Credits::default()).with_raw_json(r#"{"raw":true}"#);

    assert_eq!(snapshot.render_text(), "[credits] {\"raw\":true}\n");
    assert_eq!(snapshot.render_interactive_body(), r#"{"raw":true}"#);
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"credits","balance":null,"used":null,"plan":null}"#,
        "a script asked for fields it can address, not for a body trogonai could not read"
    );
}

#[test]
fn a_body_trogonai_did_read_is_shown_instead_of_the_one_it_arrived_in() {
    let snapshot = CreditsSnapshot::reported(Credits {
        balance: Some("10"),
        ..Credits::default()
    })
    .with_raw_json(r#"{"balance":"10","extra":true}"#);

    assert_eq!(snapshot.render_text(), "[credits] balance=10\n");
    assert_eq!(snapshot.render_interactive_body(), "balance=10");
}

#[test]
fn an_empty_answer_says_the_gateway_returned_nothing() {
    let snapshot = CreditsSnapshot::reported(Credits::default());

    assert_eq!(snapshot.render_text(), "[credits] no data returned by gateway\n");
    assert_eq!(snapshot.render_interactive_body(), "no data returned by gateway");
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"credits","balance":null,"used":null,"plan":null}"#
    );
}

#[test]
fn keeping_the_body_cannot_turn_a_failure_into_an_answer() {
    let snapshot = CreditsSnapshot::failed("gateway unavailable").with_raw_json("{}");

    assert_eq!(snapshot.render_text(), "[credits] error: gateway unavailable\n");
}

struct RecordingSource {
    answer: CreditsReport,
    asked_with: std::sync::Mutex<Vec<String>>,
}

#[async_trait]
impl CreditsSource for RecordingSource {
    async fn look_up(&self, request: &CreditsRequest<'_>) -> CreditsReport {
        let asked = format!(
            "{}/{}",
            request.credential.map_or("-", Credential::expose),
            request.tenant.map_or("-", TeamId::as_str),
        );
        self.asked_with
            .lock()
            .expect("the lock is only held to push one string")
            .push(asked);
        self.answer.clone()
    }
}

#[test]
fn a_lookup_names_the_account_it_is_asking_about() {
    let source = RecordingSource {
        answer: CreditsReport::Reported {
            balance: Some("10".to_owned()),
            used: None,
            plan: None,
            raw_json: None,
        },
        asked_with: std::sync::Mutex::new(Vec::new()),
    };
    let credential = Credential::new("gateway-key").expect("a well-formed credential");
    let tenant = TeamId::parse("team_abc").expect("a well-formed team id");

    let report = futures_executor::block_on(source.look_up(&CreditsRequest {
        credential: Some(&credential),
        tenant: Some(&tenant),
    }));

    assert_eq!(
        *source
            .asked_with
            .lock()
            .expect("the lock is only held to read one string"),
        ["gateway-key/team_abc"]
    );
    assert_eq!(report.snapshot().render_text(), "[credits] balance=10\n");
}

#[test]
fn a_lookup_that_failed_comes_back_as_something_to_show_not_something_to_handle() {
    let source = RecordingSource {
        answer: CreditsReport::failed("gateway unavailable"),
        asked_with: std::sync::Mutex::new(Vec::new()),
    };

    let report = futures_executor::block_on(source.look_up(&CreditsRequest {
        credential: None,
        tenant: None,
    }));

    assert_eq!(
        report.snapshot().render_json(),
        r#"{"kind":"credits","error":"gateway unavailable"}"#
    );
    assert_eq!(
        *source
            .asked_with
            .lock()
            .expect("the lock is only held to read one string"),
        ["-/-"],
        "a lookup with no credential is still a lookup, not a refusal to make one"
    );
}

#[test]
fn a_report_renders_the_same_as_the_snapshot_it_borrows_out() {
    let report = CreditsReport::Reported {
        balance: None,
        used: None,
        plan: None,
        raw_json: Some(r#"{"raw":true}"#.to_owned()),
    };

    assert_eq!(
        report.snapshot().render_text(),
        CreditsSnapshot::reported(Credits::default())
            .with_raw_json(r#"{"raw":true}"#)
            .render_text()
    );
}

#[test]
fn a_route_that_fronts_a_subscription_says_so_rather_than_showing_nothing() {
    let report = futures_executor::block_on(NoCredits.look_up(&CreditsRequest {
        credential: None,
        tenant: None,
    }));

    assert_eq!(
        report,
        CreditsReport::failed("Credits are unavailable for the selected provider.")
    );
}
