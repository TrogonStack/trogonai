use super::complete_response;

const COMPLETE_404: &[u8] =
    b"HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 10\r\nConnection: close\r\n\r\nNot Found\n";

#[test]
fn accepts_a_complete_final_content_length_reply() {
    assert!(complete_response(COMPLETE_404, false));
    assert!(complete_response(COMPLETE_404, true));
}

#[test]
fn accepts_a_complete_chunked_reply_without_trailing_bytes() {
    let reply = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
    assert!(complete_response(reply, false));
}

#[test]
fn rejects_interim_only_replies() {
    for status in [b"100 Continue".as_slice(), b"103 Early Hints".as_slice()] {
        let mut reply = b"HTTP/1.1 ".to_vec();
        reply.extend_from_slice(status);
        reply.extend_from_slice(b"\r\n\r\n");
        assert!(!complete_response(&reply, true), "{status:?}");
    }
}

#[test]
fn rejects_truncated_or_trailing_content_length_replies() {
    let truncated = b"HTTP/1.1 404 Not Found\r\nContent-Length: 10\r\n\r\nNot";
    assert!(!complete_response(truncated, true));
    let mut trailing = COMPLETE_404.to_vec();
    trailing.extend_from_slice(b"extra");
    assert!(!complete_response(&trailing, true));
}

#[test]
fn rejects_truncated_chunked_replies_and_trailing_bytes() {
    let truncated = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhel";
    assert!(!complete_response(truncated, true));
    let missing_terminator = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n";
    assert!(!complete_response(missing_terminator, true));
    let trailing = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\nextra";
    assert!(!complete_response(trailing, true));
}

#[test]
fn rejects_conflicting_length_and_transfer_encoding() {
    let conflicting =
        b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n";
    assert!(!complete_response(conflicting, true));
    let unsupported_encoding = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\n\r\nhello";
    assert!(!complete_response(unsupported_encoding, true));
}
