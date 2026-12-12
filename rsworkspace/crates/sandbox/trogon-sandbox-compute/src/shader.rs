use super::{DeviceError, Limits};
use wgpu::naga;

pub(super) fn parse(source: &str, entry: &str, limits: Limits) -> Result<naga::Module, DeviceError> {
    if source.len() > 256 * 1024 || entry.is_empty() || entry.len() > 256 {
        return Err(DeviceError::Invalid("shader or entry point exceeds limit"));
    }
    let module = naga::front::wgsl::parse_str(source).map_err(|_| DeviceError::Invalid("invalid WGSL"))?;
    let point = module
        .entry_points
        .iter()
        .find(|point| point.name == entry && point.stage == naga::ShaderStage::Compute)
        .ok_or(DeviceError::Invalid("missing compute entry point"))?;
    if !module.overrides.is_empty()
        || point
            .workgroup_size
            .iter()
            .zip(limits.workgroup_size)
            .any(|(&n, limit)| n == 0 || n > limit)
        || point.workgroup_size.into_iter().map(u64::from).product::<u64>() > u64::from(limits.max_invocations)
    {
        return Err(DeviceError::Invalid("unsupported workgroup dimensions or overrides"));
    }
    let mut layouts = naga::proc::Layouter::default();
    layouts
        .update(module.to_ctx())
        .map_err(|_| DeviceError::Invalid("invalid shader type layout"))?;
    let size = |ty| u64::from(layouts[ty].size);
    let workgroup: u64 = module
        .global_variables
        .iter()
        .filter(|(_, var)| var.space == naga::AddressSpace::WorkGroup)
        .map(|(_, var)| size(var.ty))
        .sum();
    let locals = module
        .functions
        .iter()
        .map(|(_, f)| f)
        .chain(module.entry_points.iter().map(|e| &e.function))
        .flat_map(|f| f.local_variables.iter().map(|(_, v)| size(v.ty)));
    let private: u64 = module
        .global_variables
        .iter()
        .filter(|(_, var)| var.space == naga::AddressSpace::Private)
        .map(|(_, var)| size(var.ty))
        .chain(locals)
        .sum();
    if workgroup > u64::from(limits.workgroup_storage_bytes)
        || private > 64 * 1024
        || module
            .types
            .iter()
            .any(|(ty, _)| size(ty) > u64::from(limits.max_buffer_bytes))
    {
        return Err(DeviceError::Invalid("shader declarations exceed device storage limits"));
    }
    Ok(module)
}
