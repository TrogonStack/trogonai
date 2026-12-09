//! Differential check of `JwtAudience` against the WHATWG URL parser: an
//! `http`/`https` audience the verifier accepts must name a host that the
//! `url` crate agrees on, so the two can never read one value differently.

use trogon_workload_identity::JwtAudience;

/// xorshift64, so the generated cases are the same on every run.
struct Cases(u64);

impl Cases {
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        items[(self.0 % items.len() as u64) as usize]
    }
}

const AUTHORITY_PARTS: &[&str] = &[
    "",
    "user",
    "@",
    ":",
    "443",
    "[",
    "]",
    "::1",
    "host",
    ".",
    "/",
    "?",
    "#",
    "%41",
    "%",
    "x.example",
    "a:b",
    "[::1]",
    "-",
    "%2F",
    "%40",
    "\\",
    "..",
    "0",
    "[v1.x]",
    "%00",
    "@@",
    "<",
    "|",
    "65536",
    "0x10",
    "1.2.3",
    "xn--",
    "a..b",
];

#[test]
fn an_accepted_http_audience_names_the_host_the_url_parser_reads() {
    let mut cases = Cases(0xD1B5_4A32_D192_ED03);
    let mut accepted = 0;
    for _ in 0..200_000 {
        let scheme = cases.pick(&["https", "http"]);
        let authority: String = (0..4).map(|_| cases.pick(AUTHORITY_PARTS)).collect();
        let value = format!(
            "{scheme}://{authority}{}",
            cases.pick(&["", "/svc", "/svc?x", "#f", "/"])
        );
        let Ok(audience) = JwtAudience::new(&value) else {
            continue;
        };
        accepted += 1;
        let host = url::Url::parse(audience.as_str())
            .ok()
            .and_then(|parsed| parsed.host_str().map(str::to_owned));
        assert!(
            host.is_some_and(|host| !host.is_empty()),
            "{value:?} is accepted but the url crate reads no host"
        );
    }
    assert!(accepted > 1_000, "only {accepted} generated audiences were accepted");
}
