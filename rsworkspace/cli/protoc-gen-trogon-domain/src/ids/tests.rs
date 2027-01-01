use buffa::ExtensionSet;
use buffa_descriptor::generated::{
    compiler::CodeGeneratorRequest,
    descriptor::{
        DescriptorProto, EnumDescriptorProto, EnumValueDescriptorProto, FieldDescriptorProto, FileDescriptorProto,
        field_descriptor_proto::Type,
    },
};
use quote::quote;
use trogonai_base_proto::trogon::uuid::v1::{
    ENUM, ENUM_VALUE, EnumOptions, EnumValueOptions, Namespace, enum_value_options::Format, namespace::Value,
};
use uuid::Uuid;

use super::generate;

const NAMESPACE: &str = "74726f67-6f6e-6169-2d61-67656e747631";

fn field(name: &str, kind: Type, type_name: &str) -> FieldDescriptorProto {
    FieldDescriptorProto {
        name: Some(name.into()),
        r#type: Some(kind),
        type_name: Some(format!(".test.v1.{type_name}")),
        ..Default::default()
    }
}

fn record(name: &str) -> DescriptorProto {
    DescriptorProto {
        name: Some(name.into()),
        field: vec![
            field("shelf_id", Type::TYPE_MESSAGE, "ShelfId"),
            field("room_id", Type::TYPE_MESSAGE, "RoomId"),
            field("kind", Type::TYPE_ENUM, "ShelfKind"),
            field("identity_version", Type::TYPE_ENUM, "ShelfIdentityVersion"),
        ],
        ..Default::default()
    }
}

fn version(number: i32, template: &str) -> EnumValueDescriptorProto {
    let mut value = EnumValueDescriptorProto {
        name: Some(format!("SHELF_IDENTITY_VERSION_V{number}")),
        number: Some(number),
        ..Default::default()
    };
    value.options.get_or_insert_default().set_extension(
        &ENUM_VALUE,
        EnumValueOptions {
            format: Format {
                template: template.into(),
                ..Default::default()
            }
            .into(),
        },
    );
    value
}

fn shelf(template: &str) -> CodeGeneratorRequest {
    let mut identity = EnumDescriptorProto {
        name: Some("ShelfIdentityVersion".into()),
        value: vec![
            EnumValueDescriptorProto {
                name: Some("SHELF_IDENTITY_VERSION_UNSPECIFIED".into()),
                number: Some(0),
                ..Default::default()
            },
            version(1, template),
        ],
        ..Default::default()
    };
    identity.options.get_or_insert_default().set_extension(
        &ENUM,
        EnumOptions {
            namespace: Namespace {
                value: Some(Value::Uuid(NAMESPACE.into())),
            }
            .into(),
        },
    );
    CodeGeneratorRequest {
        file_to_generate: vec!["test.proto".into()],
        proto_file: vec![FileDescriptorProto {
            name: Some("test.proto".into()),
            package: Some("test.v1".into()),
            message_type: vec![record("ShelfOpened"), record("ShelfState")],
            enum_type: vec![identity],
            ..Default::default()
        }],
        ..Default::default()
    }
}

fn refusal(request: &CodeGeneratorRequest) -> String {
    match generate(request) {
        Ok(generated) => format!("generated {generated}"),
        Err(error) => format!("{error:#}"),
    }
}

#[test]
fn the_rule_takes_domain_value_objects_and_returns_the_domain_id() -> anyhow::Result<()> {
    let generated = generate(&shelf("{room_id}/{kind}"))?.to_string();
    let effective = Uuid::new_v5(&Uuid::parse_str(NAMESPACE)?, b"SHELF_IDENTITY_VERSION_V1").to_string();
    for expected in [
        quote!(
            use super::{RoomId, ShelfId, ShelfKind, types};
        ),
        quote!(types::ShelfIdentityVersion::SHELF_IDENTITY_VERSION_V1),
        quote!(pub fn derive(room_id: &RoomId, kind: ShelfKind) -> Self),
        quote!(uuid!(#effective)),
        quote!([room_id.as_str(), "/", kind.as_str()].concat()),
    ] {
        assert!(
            generated.contains(&expected.to_string()),
            "missing {expected} in {generated}"
        );
    }
    Ok(())
}

#[test]
fn every_message_that_records_the_version_records_the_id_and_its_inputs() {
    for missing in ["shelf_id", "room_id", "kind"] {
        for message in 0..2 {
            let mut request = shelf("{room_id}/{kind}");
            request.proto_file[0].message_type[message]
                .field
                .retain(|field| field.name.as_deref() != Some(missing));
            let error = refusal(&request);
            assert!(
                error.contains(&format!("records the version but not {missing}")),
                "{error}"
            );
        }
    }
}

#[test]
fn an_input_has_one_type_in_every_message() {
    let mut request = shelf("{room_id}/{kind}");
    request.proto_file[0].message_type[1].field[1].type_name = Some(".test.v1.HallId".into());
    let error = refusal(&request);
    assert!(error.contains("is a HallId, elsewhere it is a RoomId"), "{error}");
}

#[test]
fn a_primitive_input_is_refused() {
    let mut request = shelf("{room_id}/{kind}");
    request.proto_file[0].message_type[0].field[1].r#type = Some(Type::TYPE_STRING);
    let error = refusal(&request);
    assert!(error.contains("ShelfOpened.room_id is not a value object"), "{error}");
}

#[test]
fn an_incomplete_rule_is_refused() {
    let mut no_namespace = shelf("{room_id}");
    no_namespace.proto_file[0].enum_type[0].options = Default::default();
    let mut second_version = shelf("{room_id}");
    second_version.proto_file[0].enum_type[0]
        .value
        .push(version(2, "{kind}"));
    let mut unrecorded = shelf("{room_id}");
    unrecorded.proto_file[0].message_type.clear();
    for (request, reason) in [
        (no_namespace, "no namespace declared"),
        (second_version, "a second version needs a lookup"),
        (unrecorded, "no selected message records ShelfIdentityVersion"),
        (shelf(""), "declares no template"),
        (shelf("shelf"), "names no input"),
        (shelf("{room_id"), "unmatched brace"),
        (shelf("room_id}"), "unmatched brace"),
        (shelf("{room id}"), "is not a field name"),
        (shelf("{room_id}{kind}"), "inputs need a separator"),
    ] {
        let error = refusal(&request);
        assert!(error.contains(reason), "expected {reason:?}, got {error}");
    }
}
