mod constants;

use constants::{FIFO_DEPTH, RX_IRQ, TIMEOUT_IRQ, TX_IRQ};

use crate::{Fault, Machine, UART, board_clock::BoardClockSource};

pub(crate) struct Uart {
    integer_divisor: u16,
    fractional_divisor: u8,
    line_control: u8,
    control: u16,
    fifo_levels: u8,
    interrupt_mask: u16,
    tx_interrupt: bool,
    rx_deadline: Option<u64>,
}

impl Default for Uart {
    fn default() -> Self {
        Self {
            integer_divisor: 0,
            fractional_divisor: 0,
            line_control: 0,
            control: 0x301,
            fifo_levels: 0x12,
            interrupt_mask: 0,
            tx_interrupt: false,
            rx_deadline: None,
        }
    }
}

impl Uart {
    fn receiver(&self) -> bool {
        self.control & 0x201 == 0x201
    }

    fn transmitter(&self) -> bool {
        self.control & 0x101 == 0x101
    }

    pub(crate) fn reset_timeout(&mut self, now: u64, bytes: usize, clock: BoardClockSource) {
        let divisor = u64::from(self.integer_divisor) * 64 + u64::from(self.fractional_divisor);
        // 32 bit times at UARTCLK=24 MHz, expressed in board counter ticks.
        self.rx_deadline = (self.receiver() && bytes != 0 && divisor != 0)
            .then(|| now.saturating_add((divisor * clock.hertz()).div_ceil(3_000_000)));
    }

    pub(crate) fn deadline(&self) -> Option<u64> {
        self.rx_deadline.filter(|_| self.interrupt_mask & TIMEOUT_IRQ != 0)
    }

    fn raw_status(&self, bytes: usize, now: u64) -> u16 {
        let threshold = if self.line_control & 16 == 0 {
            1
        } else {
            [2, 4, 8, 12, 14, 8, 8, 8][usize::from((self.fifo_levels >> 3) & 7)]
        };
        let mut status = if self.tx_interrupt { TX_IRQ } else { 0 };
        if self.receiver() && bytes >= threshold {
            status |= RX_IRQ;
        }
        if self.rx_deadline.is_some_and(|deadline| now >= deadline) {
            status |= TIMEOUT_IRQ;
        }
        status
    }

    pub(crate) fn irq(&self, bytes: usize, now: u64) -> bool {
        self.raw_status(bytes, now) & self.interrupt_mask != 0
    }

    pub(crate) fn state(&self) -> [u64; 9] {
        [
            self.integer_divisor.into(),
            self.fractional_divisor.into(),
            self.line_control.into(),
            self.control.into(),
            self.fifo_levels.into(),
            self.interrupt_mask.into(),
            self.tx_interrupt.into(),
            self.rx_deadline.is_some().into(),
            self.rx_deadline.unwrap_or(0),
        ]
    }

    pub(crate) fn restore(words: [u64; 9]) -> Result<Self, Fault> {
        let [integer, fractional, line, control, levels, mask, tx, timeout, deadline] = words;
        if integer > 0xffff
            || fractional > 63
            || line > 255
            || control & !0xff87 != 0
            || levels > 63
            || mask > 0x7ff
            || tx > 1
            || timeout > 1
            || (timeout == 0 && deadline != 0)
        {
            return Err(Fault::Snapshot);
        }
        Ok(Self {
            integer_divisor: integer as u16,
            fractional_divisor: fractional as u8,
            line_control: line as u8,
            control: control as u16,
            fifo_levels: levels as u8,
            interrupt_mask: mask as u16,
            tx_interrupt: tx != 0,
            rx_deadline: (timeout != 0).then_some(deadline),
        })
    }
}

impl Machine {
    pub(crate) fn uart_read(&mut self, offset: u64, bytes: usize) -> Result<u64, Fault> {
        if bytes > 4 || offset & 3 != 0 {
            return Err(Fault::Address(UART + offset));
        }
        let now = self.cpu.counter();
        let pending = self.input.len();
        let raw = self.uart.raw_status(pending, now);
        let value = match offset {
            0 if self.uart.receiver() => {
                let byte = self.input.pop_front().unwrap_or_default();
                self.uart.reset_timeout(now, self.input.len(), self.board_clock);
                u64::from(byte)
            }
            0x18 => {
                let depth = if self.uart.line_control & 16 == 0 {
                    1
                } else {
                    FIFO_DEPTH
                };
                0x80 | (u64::from(pending == 0) << 4) | (u64::from(pending >= depth) << 6)
            }
            0x24 => self.uart.integer_divisor.into(),
            0x28 => self.uart.fractional_divisor.into(),
            0x2c => self.uart.line_control.into(),
            0x30 => self.uart.control.into(),
            0x34 => self.uart.fifo_levels.into(),
            0x38 => self.uart.interrupt_mask.into(),
            0x3c => raw.into(),
            0x40 => (raw & self.uart.interrupt_mask).into(),
            0xfe0..=0xffc => [0x11, 0x10, 0x14, 0, 0x0d, 0xf0, 0x05, 0xb1][((offset - 0xfe0) / 4) as usize],
            _ => 0,
        };
        Ok(value & (u64::MAX >> (64 - bytes * 8)))
    }

    pub(crate) fn uart_write(&mut self, offset: u64, bytes: usize, value: u64) -> Result<(), Fault> {
        if bytes > 4 || offset & 3 != 0 {
            return Err(Fault::Address(UART + offset));
        }
        let now = self.cpu.counter();
        let value = value & (u64::MAX >> (64 - bytes * 8));
        match offset {
            0 if self.uart.transmitter() => {
                if self.uart.control & 0x80 == 0 {
                    self.output.push(value as u8);
                } else if self.uart.receiver() {
                    self.input.push_back(value as u8);
                    self.uart.reset_timeout(now, self.input.len(), self.board_clock);
                }
                self.uart.tx_interrupt = true;
            }
            0x24 => self.uart.integer_divisor = value as u16,
            0x28 => self.uart.fractional_divisor = (value & 63) as u8,
            0x2c => self.uart.line_control = value as u8,
            0x30 => {
                self.uart.control = (value & 0xff87) as u16;
                self.uart.reset_timeout(now, self.input.len(), self.board_clock);
            }
            0x34 => self.uart.fifo_levels = (value & 63) as u8,
            0x38 => self.uart.interrupt_mask = (value & 0x7ff) as u16,
            0x44 => {
                if value & u64::from(TX_IRQ) != 0 {
                    self.uart.tx_interrupt = false;
                }
                if value & u64::from(TIMEOUT_IRQ) != 0 {
                    self.uart.reset_timeout(now, self.input.len(), self.board_clock);
                }
            }
            _ => {}
        }
        Ok(())
    }
}
