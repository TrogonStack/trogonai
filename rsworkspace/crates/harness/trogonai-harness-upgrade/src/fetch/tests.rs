use trogonai_harness_host::memory::{ScriptedReply, ScriptedTransport};

use super::*;

fn base() -> CdnBase {
    CdnBase::from_override("http://127.0.0.1:43123").unwrap()
}

#[test]
fn a_stable_channel_reads_its_version_out_of_latest_txt() {
    let http = ScriptedTransport::new().answering(ScriptedReply::new(200).body(b"0.2.11\n"));
    let target = futures_executor::block_on(fetch_target(&http, Channel::Stable, &base(), None)).expect("a target");
    assert_eq!(target.version().as_str(), "0.2.11");
    assert_eq!(http.sent()[0].url, "http://127.0.0.1:43123/latest.txt");
}

#[test]
fn a_dev_channel_reads_its_build_out_of_the_manifest() {
    let http = ScriptedTransport::new().answering(ScriptedReply::json(
        r#"{"version":"0.2.11","commit":"0123456789abcdef"}"#,
    ));
    let target = futures_executor::block_on(fetch_target(&http, Channel::Dev, &base(), None)).expect("target");
    assert_eq!(target.channel(), Channel::Dev);
    assert_eq!(http.sent()[0].url, "http://127.0.0.1:43123/dev.json");
}

#[test]
fn a_version_arriving_with_whitespace_around_it_is_still_that_version() {
    let http = ScriptedTransport::new().answering(ScriptedReply::new(200).body(b" \t0.2.11\r\n"));
    assert_eq!(
        futures_executor::block_on(fetch_latest_version(&http, &base(), None)).unwrap(),
        "0.2.11"
    );
}

#[test]
fn a_host_answering_with_anything_but_two_hundred_has_not_answered() {
    let http = ScriptedTransport::new().answering(ScriptedReply::new(204));
    assert_eq!(
        futures_executor::block_on(fetch_latest_version(&http, &base(), None)),
        Err(UpgradeError::FetchFailed)
    );
}

#[test]
fn a_host_promising_more_than_the_bound_is_refused_before_its_body_is_read() {
    let http =
        ScriptedTransport::new().answering(ScriptedReply::new(200).header("content-length", "4096").body(b"0.2.11"));
    assert_eq!(
        futures_executor::block_on(fetch_latest_version(&http, &base(), None)),
        Err(UpgradeError::FetchFailed)
    );
}

#[test]
fn a_host_sending_more_than_the_bound_is_refused_even_having_promised_less() {
    let http = ScriptedTransport::new().answering(
        ScriptedReply::new(200)
            .header("content-length", "6")
            .body(&[b'a'; MAX_LATEST_VERSION_BYTES + 1]),
    );
    assert_eq!(
        futures_executor::block_on(fetch_text_bounded(
            &http,
            "http://127.0.0.1:43123/latest.txt",
            MAX_LATEST_VERSION_BYTES,
            None
        )),
        Err(UpgradeError::FetchFailed)
    );
}

#[test]
fn a_manifest_that_does_not_parse_is_a_fetch_that_did_not_happen() {
    let http = ScriptedTransport::new().answering(ScriptedReply::json("{}"));
    assert_eq!(
        futures_executor::block_on(fetch_target(&http, Channel::Dev, &base(), None)),
        Err(UpgradeError::FetchFailed)
    );
}
