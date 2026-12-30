use buffa::{EnumValue, ExtensionSet};
use buffa_descriptor::generated::{
    compiler::CodeGeneratorRequest,
    descriptor::{
        DescriptorProto, Edition, EnumDescriptorProto, EnumValueDescriptorProto, FieldDescriptorProto, FieldOptions,
        FileDescriptorProto, OneofDescriptorProto,
        feature_set::FieldPresence,
        field_descriptor_proto::{Label, Type},
    },
};
use quote::quote;
use trogonai_proto::domain_codegen::options::{self, message_options::Model};
use trogonai_proto::domain_codegen::validate;

use super::generate;

fn required_string(name: &str, number: i32) -> FieldDescriptorProto {
    let mut options = FieldOptions::default();
    options.features.get_or_insert_default().field_presence = Some(FieldPresence::LEGACY_REQUIRED);
    FieldDescriptorProto {
        name: Some(name.into()),
        number: Some(number),
        label: Some(Label::LABEL_OPTIONAL),
        r#type: Some(Type::TYPE_STRING),
        options: options.into(),
        ..Default::default()
    }
}

fn model(name: &str, role: impl Into<EnumValue<Model>>) -> DescriptorProto {
    let mut message = DescriptorProto {
        name: Some(name.into()),
        field: vec![required_string("widget_id", 1)],
        ..Default::default()
    };
    message.options.get_or_insert_default().set_extension(
        &options::MESSAGE,
        options::MessageOptions {
            model: Some(role.into()),
        },
    );
    message
}

fn inventory() -> CodeGeneratorRequest {
    let envelope = DescriptorProto {
        name: Some("WidgetEvent".into()),
        oneof_decl: vec![OneofDescriptorProto {
            name: Some("event".into()),
            ..Default::default()
        }],
        field: vec![FieldDescriptorProto {
            name: Some("widget_archived".into()),
            number: Some(1),
            label: Some(Label::LABEL_OPTIONAL),
            r#type: Some(Type::TYPE_MESSAGE),
            type_name: Some(".test.inventory.v1.WidgetArchived".into()),
            oneof_index: Some(0),
            ..Default::default()
        }],
        ..Default::default()
    };
    let file = "test/inventory/v1/widget.proto";
    CodeGeneratorRequest {
        file_to_generate: vec![file.into()],
        proto_file: vec![FileDescriptorProto {
            name: Some(file.into()),
            package: Some("test.inventory.v1".into()),
            syntax: Some("editions".into()),
            edition: Some(Edition::EDITION_2024),
            message_type: vec![
                model("ArchiveWidget", Model::MODEL_COMMAND),
                model("WidgetArchived", Model::MODEL_EVENT),
                envelope,
            ],
            ..Default::default()
        }],
        ..Default::default()
    }
}

#[test]
fn command_admission_and_event_recovery_use_the_same_id_type() -> anyhow::Result<()> {
    let (model, adapters) = generate(&inventory())?;
    let model = model.to_string();
    assert!(model.contains(&quote!(pub struct ArchiveWidget).to_string()));
    assert!(model.contains(&quote!(pub struct WidgetArchived).to_string()));
    assert_eq!(model.matches(&quote!(pub id: WidgetId).to_string()).count(), 2);

    let adapters = adapters.to_string();
    for fragment in [
        quote!(impl From<WidgetArchived> for wire::WidgetEvent),
        quote!(WidgetId::parse),
        quote!(WidgetId::from_recorded),
    ] {
        assert!(adapters.contains(&fragment.to_string()), "missing {fragment}");
    }
    assert!(!adapters.contains(&quote!(fn archived).to_string()));
    Ok(())
}

#[test]
fn command_projection_does_not_require_an_event_projection() -> anyhow::Result<()> {
    let mut request = inventory();
    request.proto_file[0].message_type[1].options = Default::default();
    let (model, adapters) = generate(&request)?;
    assert!(model.to_string().contains("ArchiveWidget"));
    assert!(!model.to_string().contains("WidgetArchived"));
    assert!(adapters.to_string().contains(&quote!(WidgetId::parse).to_string()));
    assert!(!adapters.to_string().contains("WidgetEvent"));
    Ok(())
}

#[test]
fn event_projection_does_not_require_a_command_projection() -> anyhow::Result<()> {
    let mut request = inventory();
    request.proto_file[0].message_type[0].options = Default::default();
    let (model, adapters) = generate(&request)?;
    assert!(model.to_string().contains("WidgetArchived"));
    assert!(!model.to_string().contains("ArchiveWidget"));
    assert!(adapters.to_string().contains("from_recorded"));
    assert!(!adapters.to_string().contains("ArchiveWidget"));
    Ok(())
}

#[test]
fn multiple_commands_can_have_unrelated_names_and_different_fields_from_events() -> anyhow::Result<()> {
    let mut request = inventory();
    let messages = &mut request.proto_file[0].message_type;
    messages.push(model("RecordEvent", Model::MODEL_COMMAND));
    messages[0].field.push(FieldDescriptorProto {
        r#type: Some(Type::TYPE_MESSAGE),
        type_name: Some(".test.inventory.v1.ArchiveReason".into()),
        ..required_string("reason", 2)
    });
    messages.push(DescriptorProto {
        name: Some("ArchiveReason".into()),
        field: vec![required_string("text", 1)],
        ..Default::default()
    });
    let (model, adapters) = generate(&request)?;
    let model = model.to_string();
    assert!(model.contains(&quote!(pub struct RecordEvent).to_string()));
    assert!(!model.contains(&quote!(pub struct ArchiveReason).to_string()));
    assert_eq!(model.matches(&quote!(pub reason: ArchiveReason).to_string()).count(), 1);
    let adapters = adapters.to_string();
    assert!(adapters.contains("reason_from_proto"));
    assert!(adapters.contains("reason_to_proto"));
    assert!(adapters.contains(&quote!(impl From<WidgetArchived> for wire::WidgetEvent).to_string()));
    Ok(())
}

#[test]
fn rejects_unspecified_and_unknown_model_roles() {
    for role in [EnumValue::from(Model::MODEL_UNSPECIFIED), EnumValue::from(999)] {
        let mut request = inventory();
        request.proto_file[0].message_type.push(model("ReviewInventory", role));
        assert!(generate(&request).is_err(), "accepted invalid role {role:?}");
    }
}

#[test]
fn rejects_a_command_in_the_event_envelope() {
    let mut request = inventory();
    request.proto_file[0].message_type[1] = model("WidgetArchived", Model::MODEL_COMMAND);
    assert!(generate(&request).is_err());
}

#[test]
fn rejects_an_event_outside_the_event_envelope() {
    let mut request = inventory();
    request.proto_file[0]
        .message_type
        .push(model("WidgetRestored", Model::MODEL_EVENT));
    assert!(generate(&request).is_err());
}

fn condition() -> DescriptorProto {
    let mut condition = model("Condition", Model::MODEL_VALUE_OBJECT);
    condition.field.clear();
    condition.oneof_decl.push(OneofDescriptorProto {
        name: Some("kind".into()),
        ..Default::default()
    });
    for (number, name) in [(1, "New"), (2, "Used")] {
        condition.nested_type.push(DescriptorProto {
            name: Some(name.into()),
            ..Default::default()
        });
        condition.field.push(FieldDescriptorProto {
            name: Some(name.to_lowercase()),
            number: Some(number),
            label: Some(Label::LABEL_OPTIONAL),
            r#type: Some(Type::TYPE_MESSAGE),
            type_name: Some(format!(".test.inventory.v1.Condition.{name}")),
            oneof_index: Some(0),
            ..Default::default()
        });
    }
    condition
}

#[test]
fn a_value_object_can_be_generated_without_commands_or_events() -> anyhow::Result<()> {
    let mut request = inventory();
    request.proto_file[0].message_type = vec![condition()];
    let (model, adapters) = generate(&request)?;
    assert!(model.to_string().contains(&quote!(pub enum Condition).to_string()));
    assert!(!adapters.to_string().contains("CommandWireError"));
    Ok(())
}

#[test]
fn a_value_object_cannot_silently_discard_payload_fields() {
    let mut request = inventory();
    let mut value = condition();
    value.nested_type[0].field.push(required_string("detail", 1));
    request.proto_file[0].message_type.push(value);
    assert!(generate(&request).is_err());
    request.proto_file[0].message_type = vec![model("Description", Model::MODEL_VALUE_OBJECT)];
    assert!(generate(&request).is_err());
}

#[test]
fn a_shared_value_object_is_generated_once_without_an_aggregate_id() -> anyhow::Result<()> {
    let mut request = inventory();
    let messages = &mut request.proto_file[0].message_type;
    messages.push(condition());
    for message in &mut messages[..2] {
        message.field.push(FieldDescriptorProto {
            r#type: Some(Type::TYPE_MESSAGE),
            type_name: Some(".test.inventory.v1.Condition".into()),
            ..required_string("condition", 2)
        });
    }
    let (model, adapters) = generate(&request)?;
    let model = model.to_string();
    assert_eq!(model.matches(&quote!(pub enum Condition).to_string()).count(), 1);
    assert_eq!(model.matches(&quote!(pub condition: Condition).to_string()).count(), 2);
    let adapters = adapters.to_string();
    assert!(adapters.contains(&quote!(Condition::from_wire).to_string()));
    assert_eq!(adapters.matches(&quote!(wire::Condition::from).to_string()).count(), 2);

    // The same wire shape may belong to a handwritten domain type.
    request.proto_file[0].message_type[3].options = Default::default();
    let (model, adapters) = generate(&request)?;
    assert!(!model.to_string().contains(&quote!(pub enum Condition).to_string()));
    assert!(adapters.to_string().contains("condition_from_proto"));
    Ok(())
}

#[test]
fn rejects_ambiguous_aggregate_envelopes() {
    let mut request = inventory();
    let messages = &mut request.proto_file[0].message_type;
    let mut other = messages[2].clone();
    other.name = Some("InventoryEvent".into());
    messages.push(other);
    assert!(generate(&request).is_err());
}

#[test]
fn rejects_missing_event_identity() {
    let mut request = inventory();
    request.proto_file[0].message_type[1].field.clear();
    assert!(generate(&request).is_err());
}

#[test]
fn rejects_optional_command_identity() {
    let mut request = inventory();
    request.proto_file[0].message_type[0].field[0].options = Default::default();
    assert!(generate(&request).is_err());
}

#[test]
fn never_silently_drops_an_unsupported_event_field() {
    let mut request = inventory();
    request.proto_file[0].message_type[1]
        .field
        .push(required_string("reason", 2));
    assert!(generate(&request).is_err());
}

#[test]
fn reads_source_only_options_and_ignores_unselected_imports() -> anyhow::Result<()> {
    let mut request = inventory();
    let source = request.proto_file[0].clone();
    for message in &mut request.proto_file[0].message_type {
        message.options = Default::default();
    }
    let mut imported = source.clone();
    imported.name = Some("another/aggregate.proto".into());
    imported.package = Some("test.another.v1".into());
    request.proto_file.push(imported);
    request.source_file_descriptors.push(source);
    let (model, _) = generate(&request)?;
    assert!(model.to_string().contains("ArchiveWidget"));
    request.source_file_descriptors.clear();
    assert!(generate(&request).is_err());
    Ok(())
}

fn inventory_with_condition(rules: validate::EnumRules) -> CodeGeneratorRequest {
    let mut request = inventory();
    let file = &mut request.proto_file[0];
    file.enum_type.push(EnumDescriptorProto {
        name: Some("Condition".into()),
        value: ["CONDITION_UNSPECIFIED", "CONDITION_NEW", "CONDITION_USED"]
            .into_iter()
            .zip(0..)
            .map(|(name, number)| EnumValueDescriptorProto {
                name: Some(name.into()),
                number: Some(number),
                ..Default::default()
            })
            .collect(),
        ..Default::default()
    });
    let mut options = FieldOptions::default();
    options.set_extension(
        &validate::FIELD,
        validate::FieldRules {
            required: Some(true),
            r#type: Some(rules.into()),
            ..Default::default()
        },
    );
    file.message_type.push(DescriptorProto {
        name: Some("Stock".into()),
        field: vec![FieldDescriptorProto {
            name: Some("condition".into()),
            number: Some(1),
            r#type: Some(Type::TYPE_ENUM),
            label: Some(Label::LABEL_OPTIONAL),
            type_name: Some(".test.inventory.v1.Condition".into()),
            options: options.into(),
            ..Default::default()
        }],
        ..Default::default()
    });
    request
}

#[test]
fn enum_membership_comes_from_field_rules_even_when_zero_is_allowed() -> anyhow::Result<()> {
    let request = inventory_with_condition(validate::EnumRules {
        defined_only: Some(true),
        not_in: vec![1],
        ..Default::default()
    });
    let (model, adapters) = generate(&request)?;
    assert!(
        model.to_string().contains(
            &quote!(
                pub enum Condition {
                    Unspecified,
                    Used,
                }
            )
            .to_string()
        )
    );
    assert!(!adapters.to_string().contains("CONDITION_NEW"));
    Ok(())
}

#[test]
fn closed_enum_exposes_a_typed_conversion_error() -> anyhow::Result<()> {
    let request = inventory_with_condition(validate::EnumRules {
        defined_only: Some(true),
        not_in: vec![0],
        ..Default::default()
    });
    let (model, _) = generate(&request)?;
    let error = quote! {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
        pub enum ConditionError {
            #[error("condition is missing")]
            Missing,
            #[error("unknown condition: {0}")]
            Unknown(i32),
        }
    };
    assert!(model.to_string().contains(&error.to_string()));
    Ok(())
}

#[test]
fn open_enum_does_not_become_a_closed_rust_enum() -> anyhow::Result<()> {
    let request = inventory_with_condition(validate::EnumRules {
        not_in: vec![0],
        ..Default::default()
    });
    let (model, _) = generate(&request)?;
    assert!(!model.to_string().contains("Condition"));
    Ok(())
}

#[test]
fn conflicting_rules_on_two_fields_cannot_silently_narrow_a_shared_enum() {
    let mut request = inventory_with_condition(validate::EnumRules {
        defined_only: Some(true),
        not_in: vec![0],
        ..Default::default()
    });
    let mut field = request.proto_file[0].message_type[3].field[0].clone();
    field.name = Some("previous".into());
    field.number = Some(2);
    field.options.get_or_insert_default().set_extension(
        &validate::FIELD,
        validate::FieldRules {
            required: Some(true),
            r#type: Some(
                validate::EnumRules {
                    defined_only: Some(true),
                    r#in: vec![2],
                    ..Default::default()
                }
                .into(),
            ),
            ..Default::default()
        },
    );
    request.proto_file[0].message_type[3].field.push(field);
    assert!(generate(&request).is_err());
}
