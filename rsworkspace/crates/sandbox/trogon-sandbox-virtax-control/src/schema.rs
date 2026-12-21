use anyhow::{Result, bail};
use prost_reflect::{DynamicMessage, Kind, MessageDescriptor, MethodDescriptor};
use serde_json::{Map, Value};
use virtax_client::shape::pool;

pub fn methods() -> Vec<MethodDescriptor> {
    let mut methods = Vec::new();
    for service in pool()
        .services()
        .filter(|s| s.full_name().starts_with("virtax.control."))
    {
        methods.extend(service.methods());
    }
    methods.sort_by_key(name);
    methods
}

pub fn name(method: &MethodDescriptor) -> String {
    format!("{}.{}", method.parent_service().name(), method.name())
}

pub fn method(selector: &str) -> Result<MethodDescriptor> {
    let Some((service, rpc)) = selector.split_once('.') else {
        bail!("expected Service.Method")
    };
    let service = pool()
        .services()
        .find(|s| s.full_name().starts_with("virtax.control.") && s.name() == service)
        .ok_or_else(|| anyhow::anyhow!("unknown Virtax service"))?;
    service
        .methods()
        .find(|m| m.name() == rpc)
        .ok_or_else(|| anyhow::anyhow!("unknown Virtax method"))
}

/// Parse strict protobuf JSON without including input values in errors.
pub fn parse(method: &MethodDescriptor, input: &[u8]) -> Result<DynamicMessage> {
    let mut json = serde_json::Deserializer::from_slice(input);
    let message = DynamicMessage::deserialize(method.input(), &mut json)
        .and_then(|message| json.end().map(|()| message))
        .map_err(|error| {
            anyhow::anyhow!(
                "invalid {} request at line {}, column {}",
                name(method),
                error.line(),
                error.column()
            )
        })?;
    Ok(message)
}

pub fn describe(rpc: &MethodDescriptor) -> Value {
    let mut definitions = Map::new();
    describe_message(rpc.input(), &mut definitions);
    describe_message(rpc.output(), &mut definitions);
    Value::Object(Map::from_iter([
        ("method".to_owned(), Value::String(name(rpc))),
        ("input".to_owned(), Value::from(rpc.input().full_name())),
        ("output".to_owned(), Value::from(rpc.output().full_name())),
        ("clientStreaming".to_owned(), Value::Bool(rpc.is_client_streaming())),
        ("serverStreaming".to_owned(), Value::Bool(rpc.is_server_streaming())),
        ("definitions".to_owned(), Value::Object(definitions)),
    ]))
}

fn describe_message(message: MessageDescriptor, definitions: &mut Map<String, Value>) {
    if definitions.contains_key(message.full_name()) {
        return;
    }
    definitions.insert(message.full_name().to_owned(), Value::Null);
    let mut fields = Map::new();
    for field in message.fields() {
        let kind = match field.kind() {
            Kind::Message(nested) => {
                describe_message(nested.clone(), definitions);
                nested.full_name().to_owned()
            }
            Kind::Enum(enumeration) => {
                let values = enumeration
                    .values()
                    .map(|value| value.name().to_owned())
                    .collect::<Vec<_>>();
                definitions.insert(enumeration.full_name().to_owned(), Value::from(values));
                enumeration.full_name().to_owned()
            }
            scalar => format!("{scalar:?}").to_lowercase(),
        };
        let oneof = field
            .containing_oneof()
            .filter(|_| !field.field_descriptor_proto().proto3_optional())
            .map(|group| group.name().to_owned());
        fields.insert(
            field.json_name().to_owned(),
            Value::Object(Map::from_iter([
                ("type".to_owned(), Value::String(kind)),
                ("list".to_owned(), Value::Bool(field.is_list())),
                ("map".to_owned(), Value::Bool(field.is_map())),
                ("oneof".to_owned(), Value::from(oneof)),
            ])),
        );
    }
    definitions.insert(message.full_name().to_owned(), Value::Object(fields));
}
