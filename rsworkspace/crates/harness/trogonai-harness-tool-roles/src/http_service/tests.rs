use super::*;

fn failed(error: HttpError) -> ToolNetworkCall {
    sent_request::<(), ()>(SystemTime::UNIX_EPOCH, Duration::ZERO, &Err(error))
}

#[test]
fn a_failed_request_is_recorded_under_its_variant_name_without_its_detail() {
    assert_eq!(
        failed(HttpError::ConnectionRefused).failure.as_deref(),
        Some("ConnectionRefused")
    );
    assert_eq!(
        failed(HttpError::DnsError {
            rcode: Some("NXDOMAIN".to_owned()),
            info_code: Some(3),
        })
        .failure
        .as_deref(),
        Some("DnsError")
    );
    assert_eq!(
        failed(HttpError::HttpResponseBodySize(Some(9))).failure.as_deref(),
        Some("HttpResponseBodySize")
    );
    assert_eq!(
        failed(HttpError::Connect(std::io::Error::other("refused")))
            .failure
            .as_deref(),
        Some("Connect")
    );
}

#[test]
fn an_answered_request_is_recorded_with_its_status_and_no_failure() {
    let response = http::Response::builder().status(404).body(()).expect("a response");
    let call = sent_request(SystemTime::UNIX_EPOCH, Duration::ZERO, &Ok((response, ())));
    assert_eq!(call.status, Some(404));
    assert_eq!(call.failure, None);
}
