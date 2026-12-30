use anyhow::Context;
use buffa::{ExtensionSet, Message};
use buffa_descriptor::generated::descriptor::FileDescriptorProto;
use grpc_nats_micro::{
    MethodName, MethodNameInput, ProtobufPackage, ServiceBinding, ServiceName, ServiceNameInput, ServiceVersion,
    ServiceVersionInput,
};
use trogonai_proto::nats::micro::v1alpha1::{METHOD, SERVICE};

const DESCRIPTOR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/board-service.binpb"));

pub(super) fn board_service() -> anyhow::Result<ServiceBinding> {
    bind(&FileDescriptorProto::decode_from_slice(DESCRIPTOR)?)
}

fn bind(file: &FileDescriptorProto) -> anyhow::Result<ServiceBinding> {
    let package = ProtobufPackage::new(file.package.as_deref().context("Board package missing")?)?;
    let [service] = file.service.as_slice() else {
        anyhow::bail!("expected one Board service");
    };
    let name = service.name.as_deref().context("Board service name missing")?;
    let options = service
        .options
        .extension(&SERVICE)
        .context("missing or invalid Board NATS service options")?;
    let mut binding = ServiceBinding::from_options(
        ServiceName::from_input(&ServiceNameInput::new(name))?,
        ServiceVersion::from_input(&ServiceVersionInput::new(env!("CARGO_PKG_VERSION")))?,
        Some(package),
        None,
        options,
    )?;
    for method in &service.method {
        let name = method.name.as_deref().context("Board method name missing")?;
        let options = if method.options.has_extension(&METHOD) {
            method
                .options
                .extension(&METHOD)
                .with_context(|| format!("invalid NATS options for {name}"))?
        } else {
            Default::default()
        };
        binding = binding.with_method_options(MethodName::from_input(&MethodNameInput::new(name))?, options)?;
    }
    Ok(binding)
}

#[cfg(test)]
mod tests;
