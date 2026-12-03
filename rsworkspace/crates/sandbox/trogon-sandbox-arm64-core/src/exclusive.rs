use crate::{
    Access, Fault, Machine,
    mmu::{DataAccess, DataKind},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Reservation {
    pub address: u64,
    pub bytes: usize,
}

impl Reservation {
    pub fn overlaps(self, address: u64, bytes: usize) -> bool {
        let base = self.address & !63;
        address < base.saturating_add(64) && base < address.saturating_add(bytes as u64)
    }
}

impl Machine {
    fn atomic_address(&self, op: u32, bytes: usize) -> Result<u64, Fault> {
        let address = self.cpu.memory_base(((op >> 5) & 31) as usize)?;
        if address & (bytes as u64 - 1) != 0 {
            return Err(Fault::Translation {
                address,
                access: Access::Write,
                fsc: 0x21,
            });
        }
        let physical = self.physical_data(DataAccess::write(address, bytes, self.cpu.mode, DataKind::Atomic)?)?;
        self.observe_data(address, bytes, Access::Write)?;
        self.ram_range(physical, bytes)?;
        Ok(physical)
    }

    pub(crate) fn atomic_modify(&mut self, op: u32) -> Result<(), Fault> {
        let bytes = 1usize << (op >> 30);
        let address = self.atomic_address(op, bytes)?;
        let mask = u64::MAX >> (64 - 8 * bytes);
        let value = self.cpu.read(((op >> 16) & 31) as usize, false) & mask;
        let old = self.physical_read(address, bytes)?;
        let sign = 1 << (8 * bytes - 1);
        let new = match (op >> 12) & 15 {
            0 => old.wrapping_add(value),
            1 => old & !value,
            2 => old ^ value,
            3 => old | value,
            4 => (old ^ sign).max(value ^ sign) ^ sign,
            5 => (old ^ sign).min(value ^ sign) ^ sign,
            6 => old.max(value),
            7 => old.min(value),
            8 => value,
            _ => return Err(Fault::Instruction { pc: self.cpu.pc, op }),
        };
        self.physical_write(address, bytes, new)?;
        self.cpu.write((op & 31) as usize, false, old);
        Ok(())
    }

    pub(crate) fn compare_swap(&mut self, op: u32) -> Result<(), Fault> {
        let pair = op & (1 << 23) == 0;
        let rs = ((op >> 16) & 31) as usize;
        let rt = (op & 31) as usize;
        if pair && (rs | rt) & 1 != 0 {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        let bytes = if pair { 4 << (op >> 30) } else { 1 << (op >> 30) };
        let words = if pair { 2 } else { 1 };
        let address = self.atomic_address(op, bytes * words)?;
        let mask = u64::MAX >> (64 - 8 * bytes);
        let mut old = [0; 2];
        let mut equal = true;
        for (index, entry) in old[..words].iter_mut().enumerate() {
            *entry = self.physical_read(address + (index * bytes) as u64, bytes)?;
            equal &= *entry == self.cpu.read(rs + index, false) & mask;
        }
        if equal {
            for index in 0..words {
                self.physical_write(
                    address + (index * bytes) as u64,
                    bytes,
                    self.cpu.read(rt + index, false),
                )?;
            }
        }
        for (index, value) in old[..words].iter().enumerate() {
            self.cpu.write(rs + index, false, *value);
        }
        Ok(())
    }

    pub(crate) fn ordered_transfer(&mut self, op: u32) -> Result<(), Fault> {
        let load = op & (1 << 22) != 0;
        let exclusive = op & (1 << 23) == 0;
        let rs = ((op >> 16) & 31) as usize;
        if ((load || !exclusive) && rs != 31) || (!exclusive && op & (1 << 15) == 0) {
            return Err(Fault::Instruction { pc: self.cpu.pc, op });
        }
        let bytes = 1usize << (op >> 30);
        let pair = op & (1 << 21) != 0;
        let register_count = if pair { 2 } else { 1 };
        let length = bytes * register_count;
        let access = if load { Access::Read } else { Access::Write };
        let address = self.cpu.memory_base(((op >> 5) & 31) as usize)?;
        if address & (length as u64 - 1) != 0 {
            return Err(Fault::Translation {
                address,
                access,
                fsc: 0x21,
            });
        }
        let kind = if exclusive {
            DataKind::Exclusive
        } else {
            DataKind::Ordered
        };
        let operation = if load {
            DataAccess::read(address, length, self.cpu.mode, kind)?
        } else {
            DataAccess::write(address, length, self.cpu.mode, kind)?
        };
        let physical = self.physical_data(operation)?;
        self.observe_data(address, length, access)?;
        if pair {
            self.ram_range(physical, length)?;
        }
        let reservation = Reservation {
            address: physical,
            bytes: length,
        };
        let registers = [(op & 31) as usize, ((op >> 10) & 31) as usize];
        if load {
            for (index, &register) in registers[..register_count].iter().enumerate() {
                let value = self.physical_read(physical + (index * bytes) as u64, bytes)?;
                self.cpu.write(register, false, value);
            }
            if exclusive {
                self.cpu.reservation = Some(reservation);
            }
        } else {
            let store = !exclusive || self.cpu.reservation.take() == Some(reservation);
            if store {
                for (index, &register) in registers[..register_count].iter().enumerate() {
                    self.physical_write(physical + (index * bytes) as u64, bytes, self.cpu.read(register, false))?;
                }
            }
            if exclusive {
                self.cpu.write(rs, false, u64::from(!store));
            }
        }
        Ok(())
    }
}
