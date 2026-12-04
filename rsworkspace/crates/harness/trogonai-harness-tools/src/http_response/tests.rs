use super::*;

fn head(text: &str) -> Result<ParsedHead, ResponseError> {
    parse_head(text.as_bytes())
}

#[test]
fn a_response_that_says_its_length_once_is_believed() {
    let parsed = head("HTTP/1.0 200 OK\r\nContent-Length: 5").expect("a valid head");

    assert_eq!(parsed.version, HttpVersion::Http10);
    assert_eq!(parsed.status, HttpStatus::new(200));
    assert_eq!(parsed.framing, BodyFraming::ContentLength(5));
}

#[test]
fn a_length_repeated_the_same_way_twice_is_still_one_length() {
    for text in [
        "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 5",
        "HTTP/1.1 200 OK\r\nContent-Length: 5, 5",
        "HTTP/1.1 200 OK\r\nContent-Length:\t5 ,\t5 ",
    ] {
        assert_eq!(
            head(text).expect("a valid head").framing,
            BodyFraming::ContentLength(5),
            "{text}"
        );
    }
}

#[test]
fn the_edge_of_the_status_range_is_inside_it() {
    assert_eq!(
        head("HTTP/1.1 599 Edge Status\r\nContent-Length: 0")
            .expect("a valid head")
            .status,
        HttpStatus::new(599)
    );
}

#[test]
fn a_head_that_does_not_parse_is_refused_rather_than_repaired() {
    for text in [
        "HTTP/1.2 200 OK\r\nContent-Length: 0",
        "http/1.1 200 OK\r\nContent-Length: 0",
        "HTTP/1.1 20 OK\r\nContent-Length: 0",
        "HTTP/1.1 0200 OK\r\nContent-Length: 0",
        "HTTP/1.1 200\r\nContent-Length: 0",
        "HTTP/1.1  200 OK\r\nContent-Length: 0",
        "HTTP/1.1 600 Invalid\r\nContent-Length: 0",
        "HTTP/1.1 999 Invalid\r\nContent-Length: 0",
        "HTTP/1.1 200 Bad\u{1}Reason\r\nContent-Length: 0",
        "HTTP/1.1 200 OK\r\nContent-Length : 5",
        "HTTP/1.1 200 OK\r\nBad Name: value\r\nContent-Length: 0",
        "HTTP/1.1 200 OK\r\nBad\u{1}Name: value\r\nContent-Length: 0",
        "HTTP/1.1 200 OK\r\nMissing-Colon\r\nContent-Length: 0",
        "HTTP/1.1 200 OK\r\n continuation\r\nContent-Length: 0",
        "HTTP/1.1 200 OK\r\nX-Test: bad\u{1}value\r\nContent-Length: 0",
        "HTTP/1.1 200 OK\r\nX-Test: bad\u{7f}value\r\nContent-Length: 0",
    ] {
        assert_eq!(head(text), Err(ResponseError::InvalidHttpResponse), "{text}");
    }
}

#[test]
fn a_field_broken_across_lines_is_read_as_the_one_field_it_is() {
    let parsed = head("HTTP/1.1 200 OK\r\nContent-Type: text/\r\n\t html; charset=utf-8\r\nContent-Length: 0")
        .expect("a valid head");

    assert_eq!(parsed.content_type.as_deref(), Some(&b"text/ html; charset=utf-8"[..]));
}

#[test]
fn a_length_that_is_not_a_plain_count_is_not_a_length() {
    for text in [
        "HTTP/1.1 200 OK\r\nContent-Length: ",
        "HTTP/1.1 200 OK\r\nContent-Length: ,",
        "HTTP/1.1 200 OK\r\nContent-Length: 5,,5",
        "HTTP/1.1 200 OK\r\nContent-Length: ,5",
        "HTTP/1.1 200 OK\r\nContent-Length: 5,",
        "HTTP/1.1 200 OK\r\nContent-Length: +5",
        "HTTP/1.1 200 OK\r\nContent-Length: 5 5",
        "HTTP/1.1 200 OK\r\nContent-Length: 999999999999999999999999999999999999",
    ] {
        assert_eq!(head(text), Err(ResponseError::InvalidHttpResponse), "{text}");
    }
}

#[test]
fn two_lengths_that_disagree_are_two_answers_and_neither_is_taken() {
    for text in [
        "HTTP/1.1 200 OK\r\nContent-Length: 5\r\nContent-Length: 6",
        "HTTP/1.1 200 OK\r\nContent-Length: 5, 6",
    ] {
        assert_eq!(head(text), Err(ResponseError::AmbiguousHttpFraming), "{text}");
    }
}

#[test]
fn chunked_alone_is_the_only_transfer_coding_that_is_read() {
    for text in [
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: CHUNKED",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: , chunked,",
    ] {
        assert_eq!(
            head(text).expect("a valid head").framing,
            BodyFraming::Chunked,
            "{text}"
        );
    }

    for text in [
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: , ,",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chun ked",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked; foo=bar",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip; foo",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip; foo=\"unterminated",
        "HTTP/1.0 200 OK\r\nTransfer-Encoding: chunked",
    ] {
        assert_eq!(head(text), Err(ResponseError::InvalidHttpResponse), "{text}");
    }

    for text in [
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked, chunked",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip, chunked",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip; foo=\"a,b\", chunked",
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: gzip\r\nTransfer-Encoding: chunked",
    ] {
        assert_eq!(head(text), Err(ResponseError::UnsupportedTransferEncoding), "{text}");
    }

    assert_eq!(
        head("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nContent-Length: 0"),
        Err(ResponseError::AmbiguousHttpFraming)
    );
}

#[test]
fn a_status_with_no_body_has_no_body_whatever_the_fields_say() {
    for text in [
        "HTTP/1.1 204 No Content\r\nTransfer-Encoding: gzip\r\nContent-Length: 99",
        "HTTP/1.1 304 Not Modified\r\nTransfer-Encoding: gzip\r\nContent-Length: 99",
    ] {
        assert_eq!(head(text).expect("a valid head").framing, BodyFraming::NoBody, "{text}");
    }
}

#[test]
fn a_response_that_says_nothing_about_its_body_ends_when_the_connection_does() {
    assert_eq!(
        head("HTTP/1.1 200 OK\r\nX-Test: yes").expect("a valid head").framing,
        BodyFraming::CloseDelimited
    );
}

#[test]
fn a_second_content_encoding_is_counted_and_the_first_is_the_one_kept() {
    let parsed = head("HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Encoding: br").expect("a valid head");

    assert_eq!(parsed.content_encoding.as_deref(), Some(&b"gzip"[..]));
    assert_eq!(parsed.content_encoding_count, 2);
}

#[test]
fn a_chunk_size_line_is_hexadecimal_and_then_extensions() {
    assert_eq!(parse_chunk_size_line(b"1a"), Ok(26));
    assert_eq!(parse_chunk_size_line(b"0"), Ok(0));
    assert_eq!(parse_chunk_size_line(b"4;name=value"), Ok(4));
    assert_eq!(parse_chunk_size_line(b"4;name=\"quoted;value\""), Ok(4));

    for line in [
        &b""[..],
        b";name=value",
        b"4;",
        b"4;name=",
        b"4 ",
        b"4;name=\"unterminated",
        b"4 name=value",
    ] {
        assert_eq!(
            parse_chunk_size_line(line),
            Err(ResponseError::InvalidHttpResponse),
            "{line:?}"
        );
    }
}

#[test]
fn a_body_stops_at_the_cap_rather_than_being_cut_to_fit() {
    let mut body = Vec::new();

    assert_eq!(append_capped(&mut body, b"hello", 5), Ok(()));
    assert_eq!(append_capped(&mut body, b"!", 5), Err(ResponseError::BodyTooLarge));
    assert_eq!(body, b"hello");
}
