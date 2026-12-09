use buffa::{Message, MessageName};
use grpc_nats_micro::{ContentType, ServiceFault};
use trogon_proto_preflight::{
    WireLimits, WireLimitsError, WireSchemaError, WireSchemaPool, WireStringMapProfile, WireStringMapProfileError,
    preflight_with_string_maps,
};

pub(crate) struct ControlWire {
    schema: WireSchemaPool,
    string_maps: WireStringMapProfile,
    limits: WireLimits,
}

impl ControlWire {
    pub(crate) fn new() -> Result<Self, ControlWireConfigError> {
        let schema = WireSchemaPool::from_descriptor_set_json(include_bytes!("control-descriptor.json"))?;
        let string_maps =
            schema.string_map_profile(&["trogonai.connections.connections.v1alpha1.ConnectionMetadata.LabelsEntry"])?;
        let limits = WireLimits::new(32 * 1024, 24, 4096)?;
        Ok(Self {
            schema,
            string_maps,
            limits,
        })
    }

    pub(crate) fn decode<T: Message + MessageName>(
        &self,
        bytes: &[u8],
        content_type: ContentType,
    ) -> Result<T, ServiceFault> {
        if content_type != ContentType::Protobuf {
            return Err(ServiceFault::invalid_argument("control requests require protobuf"));
        }
        let descriptor = self
            .schema
            .message_by_name(T::FULL_NAME)
            .ok_or_else(|| ServiceFault::internal("missing control request descriptor"))?;
        preflight_with_string_maps(&descriptor, bytes, self.limits, &self.string_maps)
            .map_err(|_| ServiceFault::invalid_argument("invalid control request"))?;
        T::decode_from_slice(bytes).map_err(|_| ServiceFault::invalid_argument("invalid control request"))
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum ControlWireConfigError {
    #[error("invalid Connector control descriptor")]
    Descriptor(#[from] WireSchemaError),
    #[error("invalid Connector control descriptor map profile")]
    MapProfile(#[from] WireStringMapProfileError),
    #[error("invalid Connector control wire limits")]
    Limits(#[from] WireLimitsError),
}
