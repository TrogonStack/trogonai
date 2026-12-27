use super::*;

#[test]
fn only_names_and_subdomains_of_names_are_taken() {
    for name in ["dl-cdn.alpinelinux.org", "*.alpinelinux.org"] {
        assert_eq!(name.parse::<AllowHost>().ok(), Some(AllowHost(name.to_owned())));
    }
    for other in [
        "",
        "*",
        "1.1.1.1",
        "[::1]",
        "example.com:443",
        "https://example.com",
        "a b",
    ] {
        assert!(other.parse::<AllowHost>().is_err(), "{other}");
    }
}
