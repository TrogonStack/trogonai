mod constants;
use crate::Machine;
use crate::{observation_policy::Policy, observation_refusal::Refusal};
#[cfg(feature = "boot-observation-v2")]
use constants::NAME_GUARDS;
use constants::{OWNER_GUARDS, ROOT_GUARDS};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum RootMount {
    Unavailable,
    NotPublished,
    ReadOnly,
    Writable,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum CurrentProc {
    Unavailable,
    Kernel,
    PidOne,
    Other,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum CurrentTask {
    Unavailable,
    Kernel,
    Other,
}
type ObservationResult<T> = std::result::Result<T, Refusal>;

fn require(condition: bool, reason: Refusal) -> ObservationResult<()> {
    if condition { Ok(()) } else { Err(reason) }
}

pub(super) fn unavailable() -> i64 {
    i64::from_le_bytes([
        1,
        0,
        0,
        0,
        Refusal::Uninitialized as u8,
        Refusal::Uninitialized as u8,
        0,
        0,
    ])
}

struct Reader<'a> {
    machine: &'a Machine,
    data_reads: usize,
    data_bytes: usize,
    code_bytes: usize,
    data_pieces: usize,
    table_pages: [usize; 96],
    table_pages_len: usize,
    pending_table_pages: usize,
    #[cfg(feature = "boot-observation-v2")]
    validated_proc: Option<ValidatedProc>,
}

impl<'a> Reader<'a> {
    fn new(machine: &'a Machine) -> Self {
        Self {
            machine,
            data_reads: 0,
            data_bytes: 0,
            code_bytes: 0,
            data_pieces: 0,
            table_pages: [0; 96],
            table_pages_len: 0,
            pending_table_pages: 0,
            #[cfg(feature = "boot-observation-v2")]
            validated_proc: None,
        }
    }

    fn pointer(address: u64, extent: usize) -> ObservationResult<()> {
        require(
            address >= 0xffff_8000_0000_0000
                && extent != 0
                && extent <= 1024
                && address.checked_add(extent as u64 - 1).is_some(),
            Refusal::Pointer,
        )
    }

    fn read<const N: usize>(&mut self, address: u64, policy: Policy) -> ObservationResult<[u8; N]> {
        Self::pointer(address, N)?;
        require(
            matches!(N, 1 | 2 | 4 | 8 | 16) && address.is_multiple_of(N.min(8) as u64),
            Refusal::Pointer,
        )?;
        if matches!(policy, Policy::Code) {
            require(N == 4 && self.code_bytes + N <= 1024, Refusal::Budget)?;
            self.code_bytes += N;
        } else {
            require(self.data_reads < 32 && self.data_bytes + N <= 208, Refusal::Budget)?;
            self.data_reads += 1;
            self.data_bytes += N;
        }
        let mut result = [0; N];
        for offset in (0..N).step_by(8) {
            let width = (N - offset).min(8);
            require(
                self.table_pages_len
                    .checked_add(self.pending_table_pages)
                    .is_some_and(|used| used <= self.table_pages.len() - 4),
                Refusal::Budget,
            )?;
            self.pending_table_pages += 4;
            let observation = self.machine.observer_ram_read(address + offset as u64, width, policy)?;
            for &page in &observation.table_pages[..observation.table_pages_len] {
                if !self.table_pages[..self.table_pages_len].contains(&page) {
                    require(self.table_pages_len < self.table_pages.len(), Refusal::Budget)?;
                    self.table_pages[self.table_pages_len] = page;
                    self.table_pages_len += 1;
                }
            }
            self.pending_table_pages -= 4;
            if !matches!(policy, Policy::Code) {
                self.data_pieces += 1;
            }
            result[offset..offset + width].copy_from_slice(&observation.value.to_le_bytes()[..width]);
        }
        Ok(result)
    }

    fn number(&mut self, address: u64, width: usize, policy: Policy) -> ObservationResult<u64> {
        let mut bytes = [0; 8];
        match width {
            1 => bytes[..1].copy_from_slice(&self.read::<1>(address, policy)?),
            2 => bytes[..2].copy_from_slice(&self.read::<2>(address, policy)?),
            4 => bytes[..4].copy_from_slice(&self.read::<4>(address, policy)?),
            8 => bytes.copy_from_slice(&self.read::<8>(address, policy)?),
            _ => return Err(Refusal::Pointer),
        }
        Ok(u64::from_le_bytes(bytes))
    }

    fn data(&mut self, address: u64) -> ObservationResult<u64> {
        self.number(address, 8, Policy::Data)
    }
    fn ro(&mut self, address: u64) -> ObservationResult<u64> {
        self.number(address, 8, Policy::ReadOnly)
    }
    fn pair(&mut self, address: u64) -> ObservationResult<(u64, u64)> {
        let raw = self.read::<16>(address, Policy::ReadOnly)?;
        let mut low = [0; 8];
        low.copy_from_slice(&raw[..8]);
        let mut high = [0; 8];
        high.copy_from_slice(&raw[8..]);
        Ok((u64::from_le_bytes(low), u64::from_le_bytes(high)))
    }

    fn guards(&mut self, guards: &[CodeGuard]) -> ObservationResult<()> {
        for guard in guards {
            for (index, expected) in guard.bytes.as_chunks::<4>().0.iter().enumerate() {
                require(
                    self.read::<4>(guard.address + (index * 4) as u64, Policy::Code)? == *expected,
                    Refusal::Code,
                )?;
            }
        }
        Ok(())
    }
}

fn root_mount(reader: &mut Reader<'_>) -> ObservationResult<RootMount> {
    reader.guards(ROOT_GUARDS)?;
    let global = 0xffff_fe00_0797_5818;
    let vnode = reader.data(global)?;
    if vnode == 0 {
        return Ok(RootMount::NotPublished);
    }
    require(
        vnode.is_multiple_of(8) && Reader::pointer(vnode, 0xe0).is_ok(),
        Refusal::RootPointer,
    )?;
    require(
        reader.number(vnode + 0x54, 4, Policy::Data)? & 1 != 0,
        Refusal::NotRootVnode,
    )?;
    require(
        reader.number(vnode + 0x71, 1, Policy::Data)? == 2,
        Refusal::NotDirectoryVnode,
    )?;
    let mount = reader.data(vnode + 0xd8)?;
    require(
        mount.is_multiple_of(8) && Reader::pointer(mount, 0x74).is_ok(),
        Refusal::MountPointer,
    )?;
    let flags = reader.number(mount + 0x70, 4, Policy::Data)?;
    require(flags & 0x4000 != 0, Refusal::NotRootMount)?;
    require(reader.data(global)? == vnode, Refusal::RootChanged)?;
    require(reader.data(vnode + 0xd8)? == mount, Refusal::MountChanged)?;
    Ok(if flags & 1 != 0 {
        RootMount::ReadOnly
    } else {
        RootMount::Writable
    })
}

fn current_owner(reader: &mut Reader<'_>) -> ObservationResult<(CurrentProc, CurrentTask)> {
    reader.guards(OWNER_GUARDS)?;
    let thread = reader.machine.cpu.tpidr_el1;
    Reader::pointer(thread, 8)?;
    let thread_ro = reader.data(thread.checked_add(0x410).ok_or(Refusal::Pointer)?)?;
    Reader::pointer(thread_ro, 0x30)?;
    let (low, high) = reader.pair(0xffff_fe00_0710_0c88)?;
    require(low <= thread_ro && thread_ro < high, Refusal::RoRange)?;
    let magic = reader.number(0xffff_fe00_0710_0d20, 4, Policy::ReadOnly)? as u32;
    require(
        magic.wrapping_mul((0x4000 - (thread_ro & 0x3fff)) as u32) < magic,
        Refusal::RoAlignment,
    )?;
    let metadata = reader.ro(0xffff_fe00_0710_0ce8)?;
    let ro_slot = metadata
        .checked_add((thread_ro >> 10) & 0x0000_000f_ffff_fff0)
        .ok_or(Refusal::Pointer)?;
    require(reader.number(ro_slot, 2, Policy::Data)? & 0x3ff == 3, Refusal::RoZone)?;
    require(reader.ro(thread_ro)? == thread, Refusal::Owner)?;
    let mut proc = reader.ro(thread_ro + 0x18)?;
    let task = reader.ro(thread_ro + 0x28)?;
    let kernproc = reader.ro(0xffff_fe00_071a_83d0)?;
    let kernel_task = reader.ro(0xffff_fe00_070f_f800)?;
    require(kernproc != 0 && kernel_task != 0 && task != 0, Refusal::Pointer)?;
    if proc == 0 {
        proc = kernproc;
    }
    for pointer in [task, kernel_task, proc, kernproc] {
        Reader::pointer(pointer, 1)?;
    }
    let size = reader.data(0xffff_fe00_0798_9df0)?;
    let (low, high) = reader.pair(0xffff_fe00_0710_0c38)?;
    let end = proc.checked_add(size).ok_or(Refusal::ProcRange)?;
    require(low <= proc && low <= end && end <= high, Refusal::ProcRange)?;
    let proc_slot = metadata
        .checked_add((proc >> 10) & 0x0000_000f_ffff_fff0)
        .ok_or(Refusal::Pointer)?;
    require(
        reader.number(proc_slot, 2, Policy::Data)? & 0x3ff == 25,
        Refusal::ProcZone,
    )?;
    let process = if proc == kernproc {
        CurrentProc::Kernel
    } else {
        require(size >= 0x64, Refusal::ProcRange)?;
        let pid = reader.number(proc + 0x60, 4, Policy::Data)? as u32 as i32;
        if pid == 1 {
            CurrentProc::PidOne
        } else if pid < 0 {
            CurrentProc::Unavailable
        } else {
            CurrentProc::Other
        }
    };
    #[cfg(feature = "boot-observation-v2")]
    if process != CurrentProc::Unavailable {
        reader.validated_proc = Some(ValidatedProc { address: proc, size });
    }
    Ok((
        process,
        if task == kernel_task {
            CurrentTask::Kernel
        } else {
            CurrentTask::Other
        },
    ))
}

pub(super) fn observe(machine: &Machine) -> i64 {
    let mut reader = Reader::new(machine);
    let owner = current_owner(&mut reader);
    let root = root_mount(&mut reader);
    let (root, root_reason) = match root {
        Ok(root) => (root, Refusal::None),
        Err(reason) => (RootMount::Unavailable, reason),
    };
    let (proc, task, owner_reason) = match owner {
        Ok((proc, task)) => (proc, task, Refusal::None),
        Err(reason) => (CurrentProc::Unavailable, CurrentTask::Unavailable, reason),
    };
    i64::from_le_bytes([
        1,
        root as u8,
        proc as u8,
        task as u8,
        root_reason as u8,
        owner_reason as u8,
        0,
        0,
    ])
}

struct CodeGuard {
    address: u64,
    bytes: &'static [u8],
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) fn synthetic_observation_machine() -> std::result::Result<Machine, crate::Fault> {
    tests::synthetic_machine()
}

#[cfg(feature = "boot-observation-v2")]
#[derive(Clone, Copy)]
struct ValidatedProc {
    address: u64,
    size: u64,
}

#[cfg(feature = "boot-observation-v2")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum NameHint {
    Unavailable,
    Launchd,
    Launchctl,
    ManagedInitPrefix,
    ActorAgentPrefix,
    Other,
}

#[cfg(feature = "boot-observation-v2")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum NameRefusal {
    None,
    Uninitialized,
    OwnerUnavailable,
    ProcRange,
    Pointer,
    Translation,
    Permission,
    Missing,
    Budget,
    Code,
    MissingNul,
    Empty,
}

#[cfg(feature = "boot-observation-v2")]
impl From<Refusal> for NameRefusal {
    fn from(value: Refusal) -> Self {
        match value {
            Refusal::Pointer => Self::Pointer,
            Refusal::Translation => Self::Translation,
            Refusal::Permission => Self::Permission,
            Refusal::Missing => Self::Missing,
            Refusal::Budget => Self::Budget,
            Refusal::Code => Self::Code,
            _ => Self::OwnerUnavailable,
        }
    }
}

#[cfg(feature = "boot-observation-v2")]
fn current_name(reader: &mut Reader<'_>) -> Result<NameHint, NameRefusal> {
    let proc = reader.validated_proc.ok_or(NameRefusal::OwnerUnavailable)?;
    if proc.size < 0x58d {
        return Err(NameRefusal::ProcRange);
    }
    reader.guards(NAME_GUARDS)?;
    let address = proc.address.checked_add(0x57c).ok_or(NameRefusal::Pointer)?;
    let mut bytes = [0; 17];
    for offset in [0, 4, 8, 12] {
        bytes[offset..offset + 4].copy_from_slice(&reader.read::<4>(address + offset as u64, Policy::Data)?);
    }
    bytes[16] = reader.read::<1>(address + 16, Policy::Data)?[0];
    let len = bytes
        .iter()
        .position(|&byte| byte == 0)
        .ok_or(NameRefusal::MissingNul)?;
    Ok(match &bytes[..len] {
        b"" => return Err(NameRefusal::Empty),
        b"launchd" => NameHint::Launchd,
        b"launchctl" => NameHint::Launchctl,
        b"trogon-sandbox-d" => NameHint::ManagedInitPrefix,
        b"trogon-sandbox-a" => NameHint::ActorAgentPrefix,
        _ => NameHint::Other,
    })
}

#[cfg(feature = "boot-observation-v2")]
pub(super) fn unavailable_v2() -> i64 {
    let mut bytes = unavailable().to_le_bytes();
    bytes[0] = 2;
    bytes[7] = NameRefusal::Uninitialized as u8;
    i64::from_le_bytes(bytes)
}

#[cfg(feature = "boot-observation-v2")]
pub(super) fn observe_v2(machine: &Machine) -> i64 {
    let mut reader = Reader::new(machine);
    let owner = current_owner(&mut reader);
    let root = root_mount(&mut reader);
    let name = current_name(&mut reader);
    let (root, root_reason) = match root {
        Ok(root) => (root, Refusal::None),
        Err(reason) => (RootMount::Unavailable, reason),
    };
    let (proc, task, owner_reason) = match owner {
        Ok((proc, task)) => (proc, task, Refusal::None),
        Err(reason) => (CurrentProc::Unavailable, CurrentTask::Unavailable, reason),
    };
    let (name, name_reason) = match name {
        Ok(name) => (name, NameRefusal::None),
        Err(reason) => (NameHint::Unavailable, reason),
    };
    i64::from_le_bytes([
        2,
        root as u8,
        proc as u8,
        task as u8,
        root_reason as u8,
        owner_reason as u8,
        name as u8,
        name_reason as u8,
    ])
}
