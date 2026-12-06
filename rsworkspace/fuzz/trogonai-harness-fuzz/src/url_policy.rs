use arbitrary::Arbitrary;
use trogonai_harness_tools::url_policy::{
    Redirect, Scheme, ValidatedUrl, is_public_address, normalize, redirect_target,
};

const PIECES: &[&str] = &[
    "https://",
    "http://",
    "HTTPS://",
    "ftp://",
    "https:",
    "//",
    "/",
    "?",
    "#",
    "@",
    ":",
    ".",
    "[",
    "]",
    "%",
    "%2e",
    "%2F",
    "%41",
    "..",
    "example.com",
    "WWW.Example.COM",
    "www.",
    "a",
    "b-c",
    "xn--bcher-kva",
    "localhost",
    "internal",
    "local",
    "127.0.0.1",
    "8.8.8.8",
    "0x7f",
    "010",
    "1",
    "256",
    "::1",
    "2606:4700::1",
    "::ffff:8.8.8.8",
    "fe80::1%25en0",
    ":443",
    ":80",
    ":8080",
    ":0",
    ":65536",
    "user:pass",
    "q=1&r=2",
    " ",
    "\\",
    "\u{e9}",
    "~",
];

#[derive(Debug, Clone, Arbitrary)]
pub enum Piece {
    Known(u8),
    Byte(u8),
}

#[derive(Debug, Clone, Arbitrary)]
pub struct Input {
    url: Vec<Piece>,
    location: Vec<Piece>,
}

fn text(pieces: &[Piece]) -> String {
    let mut bytes = Vec::new();
    for piece in pieces.iter().take(17) {
        match piece {
            Piece::Known(index) => bytes.extend_from_slice(PIECES[usize::from(*index) % PIECES.len()].as_bytes()),
            Piece::Byte(byte) => bytes.push(*byte),
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

fn strip_www(host: &str) -> &str {
    host.strip_prefix("www.").unwrap_or(host)
}

/// An admitted URL is HTTPS to a public host, reads back as itself, holds
/// nothing that splits a request line, and splits into the same authority when
/// read as plain text.
pub fn admitted_url_reads_back_the_same_way(url: &ValidatedUrl) {
    assert_eq!(url.scheme(), Scheme::Https);
    if let Some(address) = url.literal_address() {
        assert!(is_public_address(address));
    }

    let again = normalize(url.retrieval_url()).expect("a retrieval URL admitted once");
    assert_eq!(again.canonical_host(), url.canonical_host());
    assert_eq!(again.port(), url.port());
    assert_eq!(again.explicit_port(), url.explicit_port());
    assert_eq!(again.path_query(), url.path_query());
    assert_eq!(again.retrieval_url(), url.retrieval_url());
    assert_eq!(again.literal_address().is_none(), url.literal_address().is_none());

    assert!(url.path_query().starts_with('/'));
    assert!(
        url.path_query()
            .bytes()
            .all(|byte| byte > b' ' && byte != 0x7f && byte != b'#')
    );
    assert!(
        url.canonical_host()
            .bytes()
            .all(|byte| byte > b' ' && byte < 0x7f && !byte.is_ascii_uppercase() && !b"/?#@[]%\\".contains(&byte))
    );

    let rest = url
        .retrieval_url()
        .strip_prefix("https://")
        .expect("an https retrieval URL");
    let authority = &rest[..rest.find('/').expect("a path after the authority")];
    assert!(!authority.contains('@'));
    let (host, port) = match authority.strip_prefix('[') {
        Some(inner) => {
            let (address, after) = inner.split_once(']').expect("a closed address literal");
            (format!("[{address}]"), after.strip_prefix(':'))
        }
        None => match authority.split_once(':') {
            Some((host, port)) => (host.to_owned(), Some(port)),
            None => (authority.to_owned(), None),
        },
    };
    assert_eq!(
        port.map(|port| port.parse::<u16>().expect("a numeric port")),
        url.explicit_port()
    );
    if url.canonical_host().contains(':') {
        assert_eq!(host, format!("[{}]", url.canonical_host()));
    } else {
        assert_eq!(host, url.canonical_host());
    }
}

pub fn redirect_keeps_the_admitted_origin(current: &ValidatedUrl, location: &str) {
    let Ok(redirect) = redirect_target(current, location) else {
        return;
    };
    match redirect {
        Redirect::Follow(target) => {
            admitted_url_reads_back_the_same_way(&target);
            assert_eq!(target.port(), current.port());
            assert_eq!(strip_www(target.canonical_host()), strip_www(current.canonical_host()),);
        }
        Redirect::CrossHost(reported) => {
            let other = normalize(&reported).expect("a cross host URL admitted once");
            assert_eq!(other.retrieval_url(), reported);
        }
    }
}

pub fn check(input: &Input) {
    let Ok(url) = normalize(&text(&input.url)) else {
        return;
    };
    admitted_url_reads_back_the_same_way(&url);
    redirect_keeps_the_admitted_origin(&url, &text(&input.location));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn admitted(raw: &str) -> ValidatedUrl {
        normalize(raw).expect("an admitted URL")
    }

    #[test]
    fn a_mixed_case_host_with_a_port_reads_back_the_same_way() {
        admitted_url_reads_back_the_same_way(&admitted("HTTPS://WWW.Example.COM:8080/a?q=1#frag"));
    }

    #[test]
    fn a_public_ipv6_literal_reads_back_the_same_way() {
        admitted_url_reads_back_the_same_way(&admitted("https://[2606:4700::1]/x"));
    }

    #[test]
    fn a_www_redirect_stays_on_the_host_and_another_host_is_reported() {
        let current = admitted("https://example.com/a/b");
        redirect_keeps_the_admitted_origin(&current, "https://www.example.com/c");
        redirect_keeps_the_admitted_origin(&current, "../c?x=1");
        redirect_keeps_the_admitted_origin(&current, "https://other.example.org/");
    }

    #[test]
    fn seeds_pass_every_property() {
        crate::seeds::replay("url_policy", check);
    }
}
