use trogonai_harness_types::{GatewayTimestamp, GenerationCost, GenerationId};

use super::*;
use crate::day::MS_PER_DAY;
use crate::view::{Period, Views};

const HOUR: i64 = 3_600_000;

fn model(raw: &str) -> ModelId {
    ModelId::new(raw).expect("a model id")
}

fn record(id: &str, at_ms: i64, raw_model: &str, input: u64, output: u64) -> GenerationRecord {
    GenerationRecord {
        id: GenerationId::parse(id).expect("a generation id"),
        created_at: GatewayTimestamp::from_millis(at_ms),
        model: model(raw_model),
        cost: GenerationCost::FREE,
        tokens: GenerationTokens::new(input, output, 0, 0, None).expect("in range"),
        billable_web_search_calls: 0,
    }
}

#[test]
fn only_providers_without_usage_reports_fall_back_to_the_local_record() {
    for source in [
        CredentialSource::VercelOidcToken,
        CredentialSource::HostManaged,
        CredentialSource::Configured,
    ] {
        let sign_in = LocalSignIn::of(source, ProviderId::Gateway).expect("local");
        assert!(sign_in.label().starts_with("gateway via "));
        assert!(sign_in.label().ends_with(" (recorded locally by trogonai)"));
    }
    for source in [
        CredentialSource::TrogonaiLogin,
        CredentialSource::StoredKey,
        CredentialSource::AiGatewayApiKey,
        CredentialSource::ChatgptSubscription,
        CredentialSource::GrokSubscription,
    ] {
        assert_eq!(LocalSignIn::of(source, ProviderId::Gateway), None);
    }
}

#[test]
fn each_source_and_provider_keeps_its_own_record() {
    let oidc = LocalSignIn::of(CredentialSource::VercelOidcToken, ProviderId::Gateway);
    let host = LocalSignIn::of(CredentialSource::HostManaged, ProviderId::Gateway);
    let again = LocalSignIn::of(CredentialSource::VercelOidcToken, ProviderId::Gateway);
    let (oidc, host, again) = (oidc.unwrap(), host.unwrap(), again.unwrap());
    assert_ne!(oidc.key(), host.key());
    assert_ne!(oidc.label(), host.label());
    assert_eq!(oidc.key(), again.key());
    assert_eq!(oidc.key().as_str().len(), 64);
}

#[test]
fn a_completion_keeps_reasoning_inside_its_output() {
    let completion = Completion::new(model("m"), Some(10), Some(7), Some(3)).unwrap();
    assert_eq!(completion.tokens().output(), 7);
    assert_eq!(completion.tokens().reasoning(), Some(3));
    let clamped = Completion::new(model("m"), None, Some(2), Some(9)).unwrap();
    assert_eq!(clamped.tokens().output(), 2);
    assert_eq!(Completion::new(model("m"), None, None, Some(1)), None);
}

#[test]
fn records_land_in_the_periods_a_provider_report_would_cover() {
    let today = 20737 * MS_PER_DAY;
    let now = UnixMillis::new(today + 5 * HOUR);
    let records = [
        record("gen_01ARZ3NDEKTSV4RRFFQ69G5FA1", today + HOUR, "a", 10, 5),
        record("gen_01ARZ3NDEKTSV4RRFFQ69G5FA2", today + 2 * HOUR, "a", 1, 1),
        record("gen_01ARZ3NDEKTSV4RRFFQ69G5FA3", today - 2 * MS_PER_DAY, "b", 100, 0),
        record("gen_01ARZ3NDEKTSV4RRFFQ69G5FA4", today - 9 * MS_PER_DAY, "c", 7, 0),
    ];
    let views = Views::build(Some(&entry(&records, now)), now);
    let day = views.of(Period::Today);
    assert!(day.today_current);
    assert_eq!(day.totals.request_count, 2);
    assert_eq!(day.totals.total_tokens(), 17);
    let week = views.of(Period::Days7);
    assert_eq!(week.totals.request_count, 3);
    assert!(week.models.iter().all(|row| row.model != "c"));
    assert_eq!(views.of(Period::Month).totals.request_count, 4);
}
