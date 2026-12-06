use super::FormBody;

#[test]
fn fields_are_joined_with_an_ampersand_and_never_lead_with_one() {
    let mut form = FormBody::new();
    form.field("client_id", "client")
        .field("scope", "openid offline_access");
    assert_eq!(form.as_text(), "client_id=client&scope=openid%20offline_access");
}

#[test]
fn everything_outside_the_unreserved_set_is_escaped() {
    let mut form = FormBody::new();
    form.field("grant_type", "urn:ietf:params:oauth:grant-type:device_code");
    assert_eq!(
        form.as_text(),
        "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code"
    );
}

#[test]
fn the_unreserved_set_survives_unescaped() {
    let mut form = FormBody::new();
    form.field("k", "aZ09-_.~");
    assert_eq!(form.as_text(), "k=aZ09-_.~");
}

#[test]
fn a_body_with_one_empty_field_still_has_its_separator() {
    let mut form = FormBody::new();
    form.field("", "").field("k", "v");
    assert_eq!(form.as_text(), "=&k=v");
}
