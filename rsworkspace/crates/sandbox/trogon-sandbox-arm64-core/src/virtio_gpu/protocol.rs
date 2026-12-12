use super::{GpuConfig, commands::Resources};

pub struct ComputeReply {
    pub arg0: u64,
    pub arg1: u64,
    pub extra: Vec<u8>,
}

pub struct ComputeProtocol {
    config: GpuConfig,
    resources: Resources,
}

impl ComputeProtocol {
    pub fn new(config: GpuConfig) -> Result<Self, crate::Fault> {
        config.validate()?;
        Ok(Self {
            config,
            resources: Resources::default(),
        })
    }
    pub fn config(&self) -> &GpuConfig {
        &self.config
    }
    pub fn reset(&mut self) {
        self.resources = Resources::default();
    }
    pub fn busy(&self) -> bool {
        self.resources.busy()
    }
    pub fn execute(
        &mut self,
        request: &[u8],
        shared: &mut [u8],
        capacity: usize,
        mut host: impl FnMut(&[u8], &mut [u8], usize) -> Result<ComputeReply, i32>,
    ) -> Result<Vec<u8>, crate::Fault> {
        if capacity < 32 || shared.len() != self.config.shared_bytes() || request.len() > (32 << 20) + 40 {
            return Err(crate::Fault::Device);
        }
        let mut command = match self.resources.prepare(request, &self.config) {
            Ok(command) => command,
            Err(code) => return Ok(reply(code, 0, 0, 0, &[])),
        };
        let mut code = 0;
        let mut result = ComputeReply {
            arg0: 0,
            arg1: 0,
            extra: command.extra.clone(),
        };
        if let Some((op, handle, payload)) = command.host.take() {
            let mut wire = 1u64.to_le_bytes().to_vec();
            wire.extend(op.to_le_bytes());
            wire.extend([0; 4]);
            wire.extend(handle.to_le_bytes());
            wire.extend(payload);
            match host(&wire, shared, (capacity - 32).min(1 << 20)) {
                Ok(response) => result = response,
                Err(status) => {
                    code = status;
                    result.extra.clear();
                }
            }
        }
        if result.extra.len() > (capacity - 32).min(1 << 20) {
            code = -28;
            result.extra.clear();
        }
        let (handle, a, b) = if code == 0 {
            (
                command.handle,
                if command.arg0 == 0 { result.arg0 } else { command.arg0 },
                if command.arg1 == 0 { result.arg1 } else { command.arg1 },
            )
        } else {
            (0, 0, 0)
        };
        if code == 0 {
            self.resources.apply(command.effect, shared);
        }
        Ok(reply(code, handle, a, b, &result.extra))
    }
}

fn reply(code: i32, handle: u64, a: u64, b: u64, extra: &[u8]) -> Vec<u8> {
    let mut reply = Vec::with_capacity(32 + extra.len());
    reply.extend(code.to_le_bytes());
    reply.extend((extra.len() as u32).to_le_bytes());
    for value in [handle, a, b] {
        reply.extend(value.to_le_bytes());
    }
    reply.extend(extra);
    reply
}
