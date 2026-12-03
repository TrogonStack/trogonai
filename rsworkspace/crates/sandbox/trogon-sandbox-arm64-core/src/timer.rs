use crate::{Fault, Machine, cpu::WaitKind};

#[derive(Clone, Copy, Default)]
pub(crate) struct Timer {
    pub compare: u64,
    pub control: u8,
}

impl Timer {
    fn status(&self, counter: u64) -> u64 {
        let expired = self.control & 1 != 0 && counter >= self.compare;
        u64::from(self.control) | (u64::from(expired) << 2)
    }
}

impl Machine {
    pub(crate) fn interrupt_register(&mut self, op: u32, rt: usize) -> bool {
        if op & (1 << 21) == 0 {
            return self.gic.write_sys(op, self.cpu.read(rt, false));
        }
        if matches!(op & !31, 0xd538_c800 | 0xd538_c840 | 0xd538_cc00 | 0xd538_cc40) {
            self.sync_interrupt_lines();
        }
        if let Some(value) = self.gic.read_sys(op) {
            self.cpu.write(rt, false, value);
            return true;
        }
        false
    }

    pub(crate) fn sync_interrupt_lines(&mut self) {
        let now = self.cpu.counter();
        for (timer, id) in self.cpu.timers.iter().zip([30, 27]) {
            self.gic.set_level(id, timer.control == 1 && now >= timer.compare);
        }
        self.gic.set_level(33, self.uart.irq(self.input.len(), now));
        self.gic.set_level(36, self.block.irq_asserted());
        self.gic.set_level(37, self.net.irq_asserted());
        self.gic.set_level(
            38,
            self.gpu
                .as_ref()
                .is_some_and(crate::virtio_gpu::GpuDevice::irq_asserted),
        );
    }

    pub(crate) fn wake_from_interrupt(&mut self) -> bool {
        while self.cpu.idle {
            self.sync_interrupt_lines();
            if self.cpu.wait_kind == WaitKind::Event && self.cpu.event {
                self.cpu.event = false;
                self.cpu.resume();
                break;
            }
            if self.gic.irq_pending() || self.gic.fiq_pending() {
                if self.cpu.wait_kind == WaitKind::Event {
                    self.cpu.event = false;
                }
                self.cpu.resume();
                break;
            }
            let now = self.cpu.counter();
            let next = self
                .cpu
                .timers
                .iter()
                .filter(|timer| timer.control == 1 && timer.compare > now)
                .map(|timer| timer.compare)
                .chain(self.uart.deadline().filter(|deadline| *deadline > now))
                .map(|deadline| deadline - now)
                .chain(if self.cpu.wait_kind == WaitKind::Event {
                    self.cpu.next_counter_event(now)
                } else {
                    None
                })
                .min();
            let Some(delta) = next else { return false };
            self.cpu.idle_ticks = self.cpu.idle_ticks.wrapping_add(delta);
            self.cpu.record_counter_events(now);
        }
        true
    }

    pub(crate) fn timer_register(&mut self, op: u32) -> Result<(), Fault> {
        let rt = (op & 31) as usize;
        let timer_index = ((op >> 8) & 1) as usize;
        let kind = (op >> 5) & 7;
        let now = self.cpu.counter();
        let value = self.cpu.read(rt, false);
        let timer = &mut self.cpu.timers[timer_index];
        if op & (1 << 21) == 0 {
            match kind {
                0 => timer.compare = now.wrapping_add((value as i32 as i64) as u64),
                1 => timer.control = (value & 3) as u8,
                2 => timer.compare = value,
                _ => return Err(Fault::Instruction { pc: self.cpu.pc, op }),
            }
        } else {
            let value = match kind {
                0 => u64::from(timer.compare.wrapping_sub(now) as u32),
                1 => timer.status(now),
                2 => timer.compare,
                _ => return Err(Fault::Instruction { pc: self.cpu.pc, op }),
            };
            self.cpu.write(rt, false, value);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Timer;

    #[test]
    fn timer_status_compares_the_unsigned_counter_even_while_masked() {
        let timer = Timer {
            compare: u64::MAX,
            control: 3,
        };
        assert_eq!(timer.status(0), 3);
        assert_eq!(timer.status(u64::MAX), 7);
    }
}
