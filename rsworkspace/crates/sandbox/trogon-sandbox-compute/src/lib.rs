pub mod commands;
mod shader;
#[cfg(test)]
mod tests;

use std::{
    borrow::Cow,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

const MAX_BUFFER_BYTES: u32 = 64 << 20;
const MAX_DISPATCH_BYTES: u64 = 128 << 20;
const MAX_GROUPS: u64 = 65_536;
const GPU_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum DeviceError {
    #[error("no eligible native hardware compute device")]
    Unavailable,
    #[error("configured GPU backends must select Metal, Vulkan or DX12")]
    UnsupportedBackends,
    #[error("invalid GPU dispatch: {0}")]
    Invalid(&'static str),
    #[error("GPU rejected the dispatch: {0}")]
    Gpu(#[from] wgpu::Error),
    #[error("GPU completion failed: {0}")]
    Poll(#[from] wgpu::PollError),
    #[error("GPU mapping failed")]
    Mapping,
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_buffer_bytes: u32,
    pub max_bindings: u32,
    pub max_workgroups_per_dimension: u32,
    pub workgroup_size: [u32; 3],
    pub max_invocations: u32,
    pub workgroup_storage_bytes: u32,
    pub min_storage_offset_alignment: u32,
}

impl Limits {
    pub fn reserve_binding(self, allocated: &mut u64, bytes: usize, read_only: bool) -> Result<(), DeviceError> {
        if bytes == 0 || bytes > self.max_buffer_bytes as usize {
            return Err(DeviceError::Invalid("invalid storage binding length"));
        }
        let padded = (bytes as u64).next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT);
        let charge = if read_only { padded } else { 2 * padded };
        if charge > MAX_DISPATCH_BYTES.saturating_sub(*allocated) {
            return Err(DeviceError::Invalid(
                "aggregate storage and readback exceed dispatch limit",
            ));
        }
        *allocated += charge;
        Ok(())
    }
}

pub struct Binding {
    pub index: u32,
    pub read_only: bool,
    pub bytes: Vec<u8>,
}

pub struct Device {
    gpu: wgpu::Device,
    queue: wgpu::Queue,
    dispatch: Mutex<()>,
    failed: AtomicBool,
    #[cfg(test)]
    adapter: wgpu::AdapterInfo,
}

fn selected_backends(
    configured: Option<wgpu::Backends>,
    enabled: wgpu::Backends,
) -> Result<wgpu::Backends, DeviceError> {
    let supported = wgpu::Backends::METAL | wgpu::Backends::VULKAN | wgpu::Backends::DX12;
    let requested = match configured {
        Some(requested) if requested.is_empty() || !supported.contains(requested) => {
            return Err(DeviceError::UnsupportedBackends);
        }
        Some(requested) => requested,
        None => supported,
    };
    let backends = requested & enabled;
    if backends.is_empty() {
        return Err(DeviceError::Unavailable);
    }
    Ok(backends)
}

impl Device {
    pub fn open() -> Result<Self, DeviceError> {
        let backends = selected_backends(wgpu::Backends::from_env(), wgpu::Instance::enabled_backend_features())?;
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        for adapter in pollster::block_on(instance.enumerate_adapters(backends)) {
            let info = adapter.get_info();
            if !matches!(
                info.device_type,
                wgpu::DeviceType::DiscreteGpu | wgpu::DeviceType::IntegratedGpu
            ) || !adapter
                .get_downlevel_capabilities()
                .flags
                .contains(wgpu::DownlevelFlags::COMPUTE_SHADERS)
            {
                continue;
            }
            let descriptor = wgpu::DeviceDescriptor {
                label: Some("sandbox compute"),
                required_limits: wgpu::Limits {
                    max_buffer_size: u64::from(MAX_BUFFER_BYTES),
                    max_storage_buffer_binding_size: u64::from(MAX_BUFFER_BYTES),
                    ..wgpu::Limits::default()
                },
                ..Default::default()
            };
            if let Ok((gpu, queue)) = pollster::block_on(adapter.request_device(&descriptor)) {
                return Ok(Self {
                    gpu,
                    queue,
                    dispatch: Mutex::new(()),
                    failed: AtomicBool::new(false),
                    #[cfg(test)]
                    adapter: info,
                });
            }
        }
        Err(DeviceError::Unavailable)
    }

    pub fn limits(&self) -> Limits {
        let limits = self.gpu.limits();
        Limits {
            max_buffer_bytes: limits
                .max_storage_buffer_binding_size
                .min(limits.max_buffer_size)
                .min(u64::from(MAX_BUFFER_BYTES)) as u32,
            max_bindings: limits.max_storage_buffers_per_shader_stage.min(8),
            max_workgroups_per_dimension: limits.max_compute_workgroups_per_dimension,
            workgroup_size: [
                limits.max_compute_workgroup_size_x,
                limits.max_compute_workgroup_size_y,
                limits.max_compute_workgroup_size_z,
            ],
            max_invocations: limits.max_compute_invocations_per_workgroup,
            workgroup_storage_bytes: limits.max_compute_workgroup_storage_size,
            min_storage_offset_alignment: limits.min_storage_buffer_offset_alignment,
        }
    }

    pub fn run(&self, wgsl: &str, entry: &str, bindings: &mut [Binding], groups: [u32; 3]) -> Result<(), DeviceError> {
        let _dispatch = self.dispatch.lock().map_err(|_| DeviceError::Unavailable)?;
        if self.failed.load(Ordering::Acquire) {
            return Err(DeviceError::Unavailable);
        }
        let limits = self.limits();
        validate_dispatch(limits, bindings, groups)?;
        let shader = shader::parse(wgsl, entry, limits)?;
        let (command, readbacks) = self.scoped(|| self.prepare(shader, entry, bindings, groups))?;
        let views = self.scoped(|| {
            let submission = self.queue.submit([command]);
            let (send, receive) = mpsc::channel();
            for (_, buffer) in &readbacks {
                let send = send.clone();
                buffer.slice(..).map_async(wgpu::MapMode::Read, move |result| {
                    let _ = send.send(result);
                });
            }
            drop(send);
            if let Err(error) = self.gpu.poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(GPU_TIMEOUT),
            }) {
                self.failed.store(true, Ordering::Release);
                return Err(error.into());
            }
            for _ in &readbacks {
                receive
                    .try_recv()
                    .map_err(|_| DeviceError::Mapping)?
                    .map_err(|_| DeviceError::Mapping)?;
            }
            readbacks
                .iter()
                .map(|(index, buffer)| Ok((*index, buffer.get_mapped_range(..).map_err(|_| DeviceError::Mapping)?)))
                .collect::<Result<Vec<_>, DeviceError>>()
        })?;
        for (index, view) in views {
            let bytes = &mut bindings[index].bytes;
            let length = bytes.len();
            bytes.copy_from_slice(&view[..length]);
        }
        Ok(())
    }

    fn scoped<T>(&self, operation: impl FnOnce() -> Result<T, DeviceError>) -> Result<T, DeviceError> {
        let internal = self.gpu.push_error_scope(wgpu::ErrorFilter::Internal);
        let memory = self.gpu.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let validation = self.gpu.push_error_scope(wgpu::ErrorFilter::Validation);
        let result = operation();
        for scope in [validation, memory, internal] {
            if let Some(error) = pollster::block_on(scope.pop()) {
                return Err(error.into());
            }
        }
        result
    }

    fn prepare(
        &self,
        shader: wgpu::naga::Module,
        entry: &str,
        bindings: &[Binding],
        groups: [u32; 3],
    ) -> Result<(wgpu::CommandBuffer, Vec<(usize, wgpu::Buffer)>), DeviceError> {
        let module = self.gpu.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: None,
            source: wgpu::ShaderSource::Naga(Cow::Owned(shader)),
        });
        let layout_entries = bindings
            .iter()
            .map(|binding| wgpu::BindGroupLayoutEntry {
                binding: binding.index,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage {
                        read_only: binding.read_only,
                    },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            })
            .collect::<Vec<_>>();
        let layout = self.gpu.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &layout_entries,
        });
        let pipeline_layout = self.gpu.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = self.gpu.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
            label: None,
            layout: Some(&pipeline_layout),
            module: &module,
            entry_point: Some(entry),
            compilation_options: Default::default(),
            cache: None,
        });
        let mut buffers = Vec::with_capacity(bindings.len());
        let mut readbacks = Vec::new();
        for (index, binding) in bindings.iter().enumerate() {
            let size = (binding.bytes.len() as u64).next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT);
            let buffer = self.gpu.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: true,
            });
            buffer
                .get_mapped_range_mut(..)
                .map_err(|_| DeviceError::Mapping)?
                .slice(..binding.bytes.len())
                .copy_from_slice(&binding.bytes);
            buffer.unmap();
            buffers.push(buffer);
            if !binding.read_only {
                let readback = self.gpu.create_buffer(&wgpu::BufferDescriptor {
                    label: None,
                    size,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                });
                readbacks.push((index, readback));
            }
        }
        let entries = bindings
            .iter()
            .zip(&buffers)
            .map(|(binding, buffer)| wgpu::BindGroupEntry {
                binding: binding.index,
                resource: buffer.as_entire_binding(),
            })
            .collect::<Vec<_>>();
        let group = self.gpu.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &layout,
            entries: &entries,
        });
        let mut encoder = self.gpu.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.dispatch_workgroups(groups[0], groups[1], groups[2]);
        }
        for (index, target) in &readbacks {
            encoder.copy_buffer_to_buffer(&buffers[*index], 0, target, 0, target.size());
        }
        Ok((encoder.finish(), readbacks))
    }
}

fn validate_dispatch(limits: Limits, bindings: &[Binding], groups: [u32; 3]) -> Result<(), DeviceError> {
    if groups
        .iter()
        .any(|&count| count == 0 || count > limits.max_workgroups_per_dimension)
        || groups
            .into_iter()
            .try_fold(1_u64, |total, n| total.checked_mul(u64::from(n)))
            .is_none_or(|total| total > MAX_GROUPS)
    {
        return Err(DeviceError::Invalid("workgroup counts exceed dispatch limit"));
    }
    if bindings.len() > limits.max_bindings as usize {
        return Err(DeviceError::Invalid("too many storage bindings"));
    }
    let mut allocated = 0;
    for (index, binding) in bindings.iter().enumerate() {
        limits.reserve_binding(&mut allocated, binding.bytes.len(), binding.read_only)?;
        if bindings[..index].iter().any(|other| other.index == binding.index) {
            return Err(DeviceError::Invalid("duplicate storage binding"));
        }
    }
    Ok(())
}
