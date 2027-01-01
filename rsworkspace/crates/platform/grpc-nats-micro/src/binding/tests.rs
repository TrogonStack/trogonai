use trogon_nats::subject_conformance::SubjectViolationError;
use trogonai_base_proto::trogon::nats::micro::v1alpha1::{MethodOptions, ServiceOptions, SubjectLayout};

use super::{BindingError, SelectionError, ServiceBinding};
use crate::discovery_metadata::DiscoveryMetadata;
use crate::method_name::MethodName;
use crate::method_name_input::MethodNameInput;
use crate::protobuf_package::ProtobufPackage;
use crate::service_name::ServiceName;
use crate::service_name_input::ServiceNameInput;
use crate::service_version::ServiceVersion;
use crate::service_version_input::ServiceVersionInput;
use crate::subject_prefix::SubjectPrefix;
use crate::subject_prefix_input::SubjectPrefixInput;

const SUBJECT_PREFIX: &str = "echo.v1";

fn binding() -> ServiceBinding {
    ServiceBinding::new(
        ServiceName::from_input(&ServiceNameInput::new("EchoService")).expect("valid service name"),
        ServiceVersion::from_input(&ServiceVersionInput::new("1.0.0")).expect("valid service version"),
        SubjectPrefix::from_input(&SubjectPrefixInput::new(SUBJECT_PREFIX)).expect("valid subject prefix"),
    )
    .with_method(
        MethodName::from_input(&MethodNameInput::new("Say")).expect("valid method name"),
        DiscoveryMetadata::default(),
    )
    .expect("derive the Say subject")
}

#[test]
fn derives_endpoint_subjects_under_its_own_prefix() {
    let binding = binding();

    assert_eq!(binding.subject_prefix().expect("prefix").as_str(), SUBJECT_PREFIX);
    let endpoint = binding.endpoint("Say", None).expect("the sole Say subject");
    assert_eq!(endpoint.method_name().as_str(), "Say");
    assert_eq!(endpoint.subject().as_str(), "echo.v1.EchoService.Say");
}

#[test]
fn carries_the_description_micro_discovery_reports() {
    assert_eq!(binding().description(), None);
    assert_eq!(
        binding().with_description("Echoes what it is told").description(),
        Some("Echoes what it is told")
    );
}

/// The derivation is what can fail, so registering a method has to surface
/// that failure rather than register an endpoint nobody can reach.
#[test]
fn rejects_a_method_whose_subject_is_not_derivable() {
    let deep = (0..trogon_nats::MAX_SUBJECT_TOKENS)
        .map(|_| "a")
        .collect::<Vec<_>>()
        .join(".");
    let error = ServiceBinding::new(
        ServiceName::from_input(&ServiceNameInput::new("EchoService")).expect("valid service name"),
        ServiceVersion::from_input(&ServiceVersionInput::new("1.0.0")).expect("valid service version"),
        SubjectPrefix::from_input(&SubjectPrefixInput::new(deep.as_str())).expect("valid subject prefix"),
    )
    .with_method(
        MethodName::from_input(&MethodNameInput::new("Say")).expect("valid method name"),
        DiscoveryMetadata::default(),
    )
    .expect_err("a subject over the token budget is rejected");

    assert!(matches!(error, super::BindingError::Derivation(error) if error.method_name.as_str() == "Say"));
}

fn package_name(value: &str) -> ProtobufPackage {
    ProtobufPackage::new(value).expect("package")
}

fn method(value: &str) -> MethodName {
    MethodName::from_input(&MethodNameInput::new(value)).expect("method")
}

fn from_options(options: ServiceOptions, package: Option<ProtobufPackage>) -> Result<ServiceBinding, BindingError> {
    ServiceBinding::from_options(
        ServiceName::from_input(&ServiceNameInput::new("EchoService")).expect("name"),
        ServiceVersion::from_input(&ServiceVersionInput::new("1.0.0")).expect("version"),
        package,
        None,
        options,
    )
}

fn explicit(values: &[&str]) -> MethodOptions {
    MethodOptions {
        endpoint_subjects: values.iter().copied().map(str::to_owned).collect(),
        ..Default::default()
    }
}

#[test]
fn equivalent_layouts_collapse_to_one_subject_and_the_prefix_defaults_to_the_package() {
    let options = ServiceOptions {
        subject_layouts: vec![
            SubjectLayout::PrefixServiceMethod.into(),
            SubjectLayout::Unspecified.into(),
        ],
        ..Default::default()
    };
    let routes = from_options(options, Some(package_name("sample.v1")))
        .unwrap()
        .with_method_options(method("Say"), MethodOptions::default())
        .unwrap();
    assert_eq!(
        routes.endpoint("Say", None).unwrap().subject().as_str(),
        "sample.v1.EchoService.Say"
    );
    assert!(matches!(
        routes.endpoint("Say", Some("other.Say")),
        Err(SelectionError::NotAllowed(_))
    ));
}

#[test]
fn unknown_layouts_fail_even_when_a_method_would_override_them() {
    let options = ServiceOptions {
        subject_layouts: vec![SubjectLayout::PackageMethod.into(), buffa::EnumValue::Unknown(99)],
        ..Default::default()
    };
    assert!(matches!(
        from_options(options, None),
        Err(BindingError::UnknownLayout(99))
    ));
}

#[test]
fn explicit_subjects_replace_derivation_and_are_validated_before_registration() {
    let options = ServiceOptions {
        subject_layouts: vec![SubjectLayout::PackageMethod.into()],
        ..Default::default()
    };
    let routes = from_options(options, None).unwrap();
    assert!(matches!(
        routes
            .clone()
            .with_method_options(method("Say"), MethodOptions::default()),
        Err(BindingError::MissingPackage)
    ));
    for invalid in [
        "",
        "say",
        "echo.*",
        "echo.>",
        "echo..say",
        "echo.bad subject",
        "echo.bad\0",
    ] {
        let result = routes
            .clone()
            .with_method_options(method("Say"), explicit(&["echo.say", invalid]));
        assert!(matches!(result, Err(BindingError::InvalidSubject(_))), "{invalid:?}");
    }
    let routes = routes
        .with_method_options(method("Say"), explicit(&["echo.say", "echo.say"]))
        .unwrap();
    assert_eq!(routes.endpoint("Say", None).unwrap().subject().as_str(), "echo.say");
}

#[test]
fn another_method_cannot_claim_any_existing_subject() {
    let routes = binding();
    let overlapping = explicit(&["legacy.fail", "echo.v1.EchoService.Say"]);
    assert!(matches!(
        routes.clone().with_method_options(method("Fail"), overlapping),
        Err(BindingError::Collision(subject)) if subject.as_str() == "echo.v1.EchoService.Say"
    ));
    assert!(matches!(
        routes.with_method_options(method("Say"), explicit(&["legacy.say"])),
        Err(BindingError::DuplicateMethod(_))
    ));
}

#[test]
fn package_names_are_dotted_protobuf_identifiers() {
    assert_eq!(
        ProtobufPackage::new("acme.Echo_api.v1").unwrap().to_string(),
        "acme.Echo_api.v1"
    );
    for invalid in [
        "",
        ".echo",
        "echo.",
        "echo..v1",
        "echo.1v",
        "echo.*",
        "echo.api-v1",
        "echo.a b",
    ] {
        assert!(ProtobufPackage::new(invalid).is_err(), "{invalid:?}");
    }
}

#[test]
fn package_prefix_overflow_preserves_derivation_context() {
    let bytes = trogon_nats::MAX_SUBJECT_BYTES + 1;
    let count = trogon_nats::MAX_SUBJECT_TOKENS + 1;
    for (package, violation) in [
        (
            "a".repeat(bytes - ".EchoService.Say".len()),
            SubjectViolationError::TooLong { bytes },
        ),
        (
            vec!["a"; count - 2].join("."),
            SubjectViolationError::TooManyTokens { count },
        ),
    ] {
        let options = ServiceOptions {
            subject_layouts: vec![SubjectLayout::PrefixServiceMethod.into()],
            ..Default::default()
        };
        let error = from_options(options, Some(package_name(&package)))
            .unwrap()
            .with_method_options(method("Say"), MethodOptions::default())
            .expect_err("the derived route exceeds the subject budget");
        let BindingError::Derivation(error) = error else {
            panic!("expected a derivation error, got {error:?}");
        };
        assert_eq!(error.subject_prefix.to_string(), package);
        assert_eq!(error.service_name.as_str(), "EchoService");
        assert_eq!(error.method_name.as_str(), "Say");
        assert_eq!(error.source, violation);
    }
}

#[test]
fn package_routes_apply_the_byte_budget_to_the_complete_subject() {
    for (layout, suffix) in [
        (SubjectLayout::PackageMethod, ".Say"),
        (SubjectLayout::PrefixServiceMethod, ".EchoService.Say"),
    ] {
        let options = ServiceOptions {
            subject_layouts: vec![layout.into()],
            ..Default::default()
        };
        let limit = trogon_nats::MAX_SUBJECT_BYTES - suffix.len();
        for length in [129, limit] {
            let package = "a".repeat(length);
            let routes = from_options(options.clone(), Some(package_name(&package)))
                .unwrap()
                .with_method_options(method("Say"), MethodOptions::default())
                .unwrap();
            assert_eq!(
                routes.endpoint("Say", None).unwrap().subject().as_str(),
                format!("{package}{suffix}")
            );
        }

        let routes = from_options(options, Some(package_name(&"a".repeat(limit + 1)))).unwrap();
        assert!(
            routes
                .clone()
                .with_method_options(method("Say"), MethodOptions::default())
                .is_err()
        );
        let remapped = routes
            .with_method_options(method("Say"), explicit(&["echo.say"]))
            .unwrap();
        assert_eq!(remapped.endpoint("Say", None).unwrap().subject().as_str(), "echo.say");
    }
}
