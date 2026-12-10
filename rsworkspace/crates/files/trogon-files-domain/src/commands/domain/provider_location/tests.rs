use super::*;

#[test]
fn accepts_https_urls() {
    let location = ProviderLocation::new("https://files.example.com/download/F1").unwrap();
    assert_eq!(location.download_url(), "https://files.example.com/download/F1");
    assert_eq!(ProviderLocation::try_from(&location.to_proto()).unwrap(), location);
}

#[test]
fn refuses_other_schemes_and_hostless_urls() {
    assert_eq!(
        ProviderLocation::new("http://files.example.com/F1"),
        Err(ProviderLocationError::NotHttps)
    );
    assert_eq!(ProviderLocation::new("https://"), Err(ProviderLocationError::NotHttps));
    assert_eq!(
        ProviderLocation::new("https:///F1"),
        Err(ProviderLocationError::NotHttps)
    );
}

#[test]
fn refuses_whitespace_and_oversized_urls() {
    assert_eq!(
        ProviderLocation::new("https://files.example.com/a b"),
        Err(ProviderLocationError::InvalidCharacter)
    );
    let long = format!("https://files.example.com/{}", "a".repeat(DOWNLOAD_URL_MAX_LEN));
    assert_eq!(ProviderLocation::new(long), Err(ProviderLocationError::TooLong));
}
