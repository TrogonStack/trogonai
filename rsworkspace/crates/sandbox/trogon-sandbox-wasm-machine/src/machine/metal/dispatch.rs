use std::{collections::BTreeMap, ops::Range};

use super::{Error, Metal, Slot, device::Binding, translation};
use crate::Machine;

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Shader {
    wgsl: String,
    entry_point: String,
    bindings: Vec<ShaderBinding>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShaderBinding {
    group: u32,
    binding: u32,
    read_only: bool,
}

fn region(buffer: &Range<usize>, offset: usize, count: usize) -> Result<Range<usize>, Error> {
    let start = buffer.start.checked_add(offset).ok_or(Error::Invalid)?;
    let end = start
        .checked_add(count)
        .filter(|end| *end <= buffer.end)
        .ok_or(Error::Invalid)?;
    Ok(start..end)
}

impl Metal {
    fn buffer(&self, handle: u64) -> Result<&Range<usize>, Error> {
        self.objects.buffers.get(&handle).ok_or(Error::Invalid)
    }

    pub(super) fn blit_copy(
        &self,
        machine: &mut Machine,
        from: u64,
        read: usize,
        to: u64,
        write: usize,
        n: usize,
    ) -> Result<(), Error> {
        let src = region(self.buffer(from)?, read, n)?;
        let dst = region(self.buffer(to)?, write, n)?;
        let memory = machine.metal_memory()?;
        if src.end > memory.len() || dst.end > memory.len() {
            return Err(Error::Invalid);
        }
        memory.copy_within(src, dst.start);
        Ok(())
    }

    pub(super) fn blit_fill(
        &self,
        machine: &mut Machine,
        to: u64,
        offset: usize,
        n: usize,
        value: u8,
    ) -> Result<(), Error> {
        let dst = region(self.buffer(to)?, offset, n)?;
        machine.metal_memory()?.get_mut(dst).ok_or(Error::Invalid)?.fill(value);
        Ok(())
    }

    pub(super) fn require_pipeline(&self, handle: u64) -> Result<(), Error> {
        self.objects
            .pipelines
            .contains_key(&handle)
            .then_some(())
            .ok_or(Error::Invalid)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn dispatch(
        &self,
        m: &mut Machine,
        pipeline: u64,
        slots: &BTreeMap<u32, Slot>,
        mut grid: [u32; 3],
        group: [u32; 3],
        as_threads: bool,
        dynamic: u32,
    ) -> Result<(), Error> {
        let limits = self.device.limits();
        let mut threads = 1u32;
        for (i, dimension) in grid.iter_mut().enumerate() {
            if group[i] == 0 || group[i] > limits.workgroup_size[i] {
                return Err(Error::Invalid);
            }
            threads = threads.checked_mul(group[i]).ok_or(Error::Limit)?;
            if as_threads {
                if !dimension.is_multiple_of(group[i]) {
                    return Err(Error::Unsupported);
                }
                *dimension /= group[i];
            }
            if *dimension > limits.max_workgroups_per_dimension {
                return Err(Error::Limit);
            }
        }
        if threads > limits.max_invocations || dynamic > limits.workgroup_storage_bytes {
            return Err(Error::Limit);
        }
        let f = self.objects.pipelines.get(&pipeline).ok_or(Error::Invalid)?;
        let length = m.with_input(&f.library.code.bytes, |m, lp, ln| {
            m.with_input(&f.name.bytes, |m, np, nn| {
                m.with_input(&f.constants.bytes, |m, cp, cn| {
                    m.call(
                        "vm_metal_compile_metallib",
                        (lp, ln, np, nn, group[0], group[1], group[2], cp, cn, dynamic),
                    )
                })
            })
        })?;
        let encoded = translation(m, length)?;
        let shader: Shader = serde_json::from_slice(&encoded).map_err(|_| Error::Invalid)?;
        if shader.bindings.len() > limits.max_bindings.min(31) as usize {
            return Err(Error::Limit);
        }
        let mut bindings = Vec::new();
        let mut regions = Vec::<(Range<usize>, bool)>::new();
        let mut readbacks = Vec::new();
        let mut aggregate = 0u64;
        let shared = m.metal_memory()?;
        for b in shader.bindings {
            if b.group != 0 || b.binding >= 31 || bindings.iter().any(|x: &Binding| x.index == b.binding) {
                return Err(Error::Invalid);
            }
            let bytes = match slots.get(&b.binding).ok_or(Error::Invalid)? {
                Slot::Bytes(bytes) if b.read_only => bytes.as_slice(),
                Slot::Bytes(_) => return Err(Error::Invalid),
                Slot::Buffer { handle, offset } => {
                    let buffer = self.buffer(*handle)?;
                    let start = buffer
                        .start
                        .checked_add(*offset)
                        .filter(|s| *s < buffer.end)
                        .ok_or(Error::Invalid)?;
                    let range = start..buffer.end;
                    if regions
                        .iter()
                        .any(|(r, ro)| r.start < range.end && range.start < r.end && !(*ro && b.read_only))
                    {
                        return Err(Error::Invalid);
                    }
                    if !b.read_only {
                        readbacks.push((bindings.len(), range.clone()));
                    }
                    regions.push((range.clone(), b.read_only));
                    shared.get(range).ok_or(Error::Invalid)?
                }
            };
            limits.reserve_binding(&mut aggregate, bytes.len(), b.read_only)?;
            bindings.push(Binding {
                index: b.binding,
                read_only: b.read_only,
                bytes: bytes.to_vec(),
            });
        }
        self.device
            .run(&shader.wgsl, &shader.entry_point, &mut bindings, grid)?;
        for (i, range) in readbacks {
            shared[range].copy_from_slice(&bindings[i].bytes);
        }
        Ok(())
    }
}
