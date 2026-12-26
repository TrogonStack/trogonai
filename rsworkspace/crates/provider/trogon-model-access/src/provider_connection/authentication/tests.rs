use super::*;

#[test]
fn a_binding_that_names_no_authentication_or_gateway_mode_is_refused() {
    let undeclared = v1alpha1::CredentialBindingConfiguration::default();
    let modeless = v1alpha1::CredentialBindingConfiguration {
        authentication: Some(Authentication::Gateway(Box::default())),
        ..Default::default()
    };

    assert_eq!(
        executable_authentication(None),
        Err(RefusedAuthenticationError::Unspecified)
    );
    assert_eq!(
        executable_authentication(Some(&undeclared)),
        Err(RefusedAuthenticationError::Unspecified)
    );
    assert_eq!(
        executable_authentication(Some(&modeless)),
        Err(RefusedAuthenticationError::GatewayModeUnspecified)
    );
}
