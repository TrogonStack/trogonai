use super::*;
use trogonai_base_proto::trogon::nats::micro::v1alpha1::{MethodOptions, SubjectLayout};

#[test]
fn board_keeps_its_discovery_identity_and_existing_subjects() {
    let binding = board_service().unwrap();
    assert_eq!(binding.name().as_str(), "BoardService");
    assert_eq!(binding.version().as_str(), "0.1.0");
    assert_eq!(binding.description(), Some("Board coordination API"));
    assert!(!binding.methods().is_empty());
    for method in binding.methods() {
        let name = method.method_name().as_str();
        let subject = format!("trogonai.board.v1alpha1.{name}");
        assert!(binding.endpoint(name, Some(&subject)).is_ok(), "{name}");
    }
}

#[test]
fn method_options_replace_the_service_layouts_and_reject_collisions() {
    let mut file = FileDescriptorProto::decode_from_slice(DESCRIPTOR).unwrap();
    let service = &mut file.service[0];
    let mut options = service.options.extension(&SERVICE).unwrap();
    options.subject_layouts = vec![
        SubjectLayout::PackageMethod.into(),
        SubjectLayout::PrefixServiceMethod.into(),
    ];
    service.options.get_or_insert_default().set_extension(&SERVICE, options);
    let routes = MethodOptions {
        endpoint_subjects: vec!["board.custom".into(), "board.custom".into()],
        ..Default::default()
    };
    let method = service
        .method
        .iter_mut()
        .find(|m| m.name.as_deref() == Some("GetBoard"))
        .unwrap();
    method
        .options
        .get_or_insert_default()
        .set_extension(&METHOD, routes.clone());
    let binding = bind(&file).unwrap();
    assert_eq!(
        binding.endpoint("GetBoard", None).unwrap().subject().as_str(),
        "board.custom"
    );
    assert!(
        binding
            .endpoint("Tail", Some("trogonai.board.v1alpha1.BoardService.Tail"))
            .is_ok()
    );

    let other = file.service[0]
        .method
        .iter_mut()
        .find(|m| m.name.as_deref() == Some("Tail"))
        .unwrap();
    other.options.get_or_insert_default().set_extension(&METHOD, routes);
    assert!(matches!(
        bind(&file).unwrap_err().downcast_ref::<grpc_nats_micro::BindingError>(),
        Some(grpc_nats_micro::BindingError::Collision(_))
    ));
}

#[test]
fn malformed_method_options_never_fall_back_to_inherited_routes() {
    let mut file = FileDescriptorProto::decode_from_slice(DESCRIPTOR).unwrap();
    let method = &mut file.service[0].method[0];
    let options = method.options.get_or_insert_default();
    options.unknown_fields_mut().push(buffa::UnknownField {
        number: METHOD.number(),
        data: buffa::UnknownFieldData::LengthDelimited(vec![0xff]),
    });
    assert!(bind(&file).unwrap_err().to_string().contains("invalid NATS options"));
}
