use std::collections::BTreeMap;
use std::io::{Read, Write};

use crate::constants::MAX_HEADER_BYTES;
use crate::{EgressError, MAX_BODY_BYTES};

pub(crate) struct Request {
    pub method: String,
    pub target: String,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

pub(crate) fn read_request(stream: &mut impl Read) -> Result<Request, EgressError> {
    let mut wire = Vec::new();
    while !wire.ends_with(b"\r\n\r\n") {
        if wire.len() == MAX_HEADER_BYTES {
            return Err(EgressError::Limit);
        }
        let mut byte = [0];
        stream.read_exact(&mut byte)?;
        wire.push(byte[0]);
    }
    let mut slots = [httparse::EMPTY_HEADER; 128];
    let mut parsed = httparse::Request::new(&mut slots);
    if !parsed.parse(&wire).map_err(|_| EgressError::Protocol)?.is_complete() || parsed.version != Some(1) {
        return Err(EgressError::Protocol);
    }
    let mut headers = BTreeMap::new();
    for header in parsed.headers {
        let name = header.name.to_ascii_lowercase();
        let value = std::str::from_utf8(header.value)
            .map_err(|_| EgressError::Protocol)?
            .to_owned();
        if headers.insert(name, value).is_some() {
            return Err(EgressError::Protocol);
        }
    }
    if headers.contains_key("transfer-encoding") || headers.contains_key("expect") || headers.contains_key("upgrade") {
        return Err(EgressError::Protocol);
    }
    let length = headers
        .get("content-length")
        .map(|value| value.parse::<usize>().map_err(|_| EgressError::Protocol))
        .transpose()?
        .unwrap_or(0);
    if length > MAX_BODY_BYTES {
        return Err(EgressError::Limit);
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body)?;
    Ok(Request {
        method: parsed.method.ok_or(EgressError::Protocol)?.into(),
        target: parsed.path.ok_or(EgressError::Protocol)?.into(),
        headers,
        body,
    })
}

pub(crate) struct Response {
    pub status: u16,
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

pub(crate) fn write_response(stream: &mut impl Write, response: Response) -> Result<(), EgressError> {
    write!(
        stream,
        "HTTP/1.1 {} Response\r\nConnection: close\r\nContent-Length: {}\r\n",
        response.status,
        response.body.len()
    )?;
    for (name, value) in response.headers {
        if !hop_by_hop(&name) && !matches!(name.as_str(), "content-length" | "content-encoding") {
            write!(stream, "{name}: {value}\r\n")?;
        }
    }
    stream.write_all(b"\r\n")?;
    stream.write_all(&response.body)?;
    stream.flush()?;
    Ok(())
}

pub(crate) fn write_error(stream: &mut impl Write, error: &EgressError) -> Result<(), EgressError> {
    let status = match error {
        EgressError::Denied | EgressError::SecretScope => 403,
        EgressError::Limit => 413,
        EgressError::Protocol | EgressError::Configuration(_) => 400,
        _ => 502,
    };
    write_response(
        stream,
        Response {
            status,
            headers: BTreeMap::new(),
            body: format!("{error}\n").into_bytes(),
        },
    )
}

pub(crate) fn hop_by_hop(name: &str) -> bool {
    matches!(
        name,
        "connection"
            | "proxy-connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}
