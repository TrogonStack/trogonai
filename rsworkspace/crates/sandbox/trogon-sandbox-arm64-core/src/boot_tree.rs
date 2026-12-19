use crate::{Fault, Machine, UART, board_clock::BoardClockSource};
use crate::{
    gic::{DISTRIBUTOR, REDISTRIBUTOR},
    virtio_pci::{BAR_WINDOW, BAR_WINDOW_BYTES, ECAM, ECAM_BYTES},
};
use std::io::Read;

#[derive(Default)]
struct Tree {
    structure: Vec<u8>,
    strings: Vec<u8>,
}
impl Tree {
    fn cells(&mut self, key: &str, cells: &[u32]) {
        let bytes: Vec<u8> = cells.iter().flat_map(|v| v.to_be_bytes()).collect();
        self.property(key, &bytes);
    }

    fn interrupt_controller(&mut self) {
        self.node(&format!("interrupt-controller@{DISTRIBUTOR:x}"));
        self.property("compatible", b"arm,gic-v3\0");
        self.property("interrupt-controller", &[]);
        self.cells("#interrupt-cells", &[3]);
        self.cells("#address-cells", &[2]);
        self.cells("#size-cells", &[2]);
        self.cells("phandle", &[0x8001]);
        self.property(
            "reg",
            &[DISTRIBUTOR, 0x10000, REDISTRIBUTOR, 0x20000]
                .map(u64::to_be_bytes)
                .concat(),
        );
        self.property("ranges", &[]);
        self.end();
    }

    fn pci_host(&mut self) {
        self.node(&format!("pcie@{ECAM:x}"));
        self.property("compatible", b"pci-host-ecam-generic\0");
        self.property("device_type", b"pci\0");
        self.cells("#address-cells", &[3]);
        self.cells("#size-cells", &[2]);
        self.cells("#interrupt-cells", &[1]);
        self.cells("bus-range", &[0, 255]);
        self.property("reg", &[ECAM.to_be_bytes(), ECAM_BYTES.to_be_bytes()].concat());
        self.cells(
            "ranges",
            &[
                0x0200_0000,
                0,
                BAR_WINDOW as u32,
                0,
                BAR_WINDOW as u32,
                0,
                BAR_WINDOW_BYTES as u32,
                0x4300_0000,
                0x80,
                0,
                0x80,
                0,
                0x40,
                0,
            ],
        );
        self.property("dma-coherent", &[]);
        self.cells("interrupt-map-mask", &[0xf800, 0, 0, 7]);
        self.cells(
            "interrupt-map",
            &[
                1 << 11,
                0,
                0,
                1,
                0x8001,
                0,
                0,
                0,
                4,
                4,
                2 << 11,
                0,
                0,
                1,
                0x8001,
                0,
                0,
                0,
                5,
                4,
                3 << 11,
                0,
                0,
                1,
                0x8001,
                0,
                0,
                0,
                6,
                4,
            ],
        );
        self.end();
    }
    fn word(&mut self, n: u32) {
        self.structure.extend(n.to_be_bytes());
    }
    fn pad(&mut self) {
        self.structure.resize(self.structure.len().next_multiple_of(4), 0);
    }
    fn node(&mut self, name: &str) {
        self.word(1);
        self.structure.extend(name.as_bytes());
        self.structure.push(0);
        self.pad();
    }
    fn end(&mut self) {
        self.word(2);
    }
    fn property(&mut self, key: &str, value: &[u8]) {
        self.word(3);
        self.word(value.len() as u32);
        self.word(self.strings.len() as u32);
        self.strings.extend(key.as_bytes());
        self.strings.push(0);
        self.structure.extend(value);
        self.pad();
    }
    fn finish(mut self) -> Vec<u8> {
        self.word(9);
        let strings = 56 + self.structure.len();
        let mut out = Vec::new();
        for n in [
            0xd00d_feed,
            (strings + self.strings.len()) as u32,
            56,
            strings as u32,
            40,
            17,
            16,
            0,
            self.strings.len() as u32,
            self.structure.len() as u32,
        ] {
            out.extend(n.to_be_bytes());
        }
        out.extend([0; 16]);
        out.extend(self.structure);
        out.extend(self.strings);
        out
    }
}

impl Machine {
    pub(crate) fn boot_data(
        &mut self,
        initrd: &[u8],
        gzip: bool,
        args: &[u8],
        seed: &[u8],
        minimum: usize,
    ) -> Result<(), Fault> {
        let linux = seed.len() == 32;
        let darwin = seed.len() == 32 + 256;
        if args.contains(&0) || args.len() > 65535 || !(linux || darwin) {
            return Err(Fault::Image);
        }
        if darwin && seed[32..].iter().all(|byte| *byte == 0) {
            return Err(Fault::Image);
        }
        self.board_clock = BoardClockSource::LegacyOneMhz;
        if darwin {
            self.board_clock = BoardClockSource::DarwinGenericOneGhz;
            if args.split(u8::is_ascii_whitespace).any(|token| token == b"-trgclone") {
                self.clone_gate = crate::ram_clone::CloneGate::Ready;
            }
        }
        let mut raw = Vec::new();
        let initrd = if gzip {
            flate2::read::GzDecoder::new(initrd)
                .take(self.ram.len() as u64 + 1)
                .read_to_end(&mut raw)
                .map_err(|_| Fault::Image)?;
            raw.as_slice()
        } else {
            initrd
        };
        let off = self.ram.len().checked_sub(initrd.len()).ok_or(Fault::Image)? & !4095;
        let start = self.base + off as u64;
        let end = start + initrd.len() as u64;
        let mut t = Tree::default();
        t.node("");
        t.property("compatible", b"trogon,arm64\0");
        t.property("#address-cells", &2u32.to_be_bytes());
        t.property("#size-cells", &2u32.to_be_bytes());
        t.cells("interrupt-parent", &[0x8001]);
        t.node("chosen");
        let mut command = args.to_vec();
        command.push(0);
        t.property("bootargs", &command);
        t.property("rng-seed", &seed[..32]);
        if darwin {
            t.property("random-seed", &seed[32..]);
        }
        t.property("linux,initrd-start", &start.to_be_bytes());
        t.property("linux,initrd-end", &end.to_be_bytes());
        t.property("stdout-path", b"/uart@9000000\0");
        t.end();
        t.node(&format!("memory@{:x}", self.base));
        t.property("device_type", b"memory\0");
        t.property(
            "reg",
            &[self.base.to_be_bytes(), (self.ram.len() as u64).to_be_bytes()].concat(),
        );
        t.end();
        t.node("cpus");
        t.property("#address-cells", &1u32.to_be_bytes());
        t.property("#size-cells", &0u32.to_be_bytes());
        t.node("cpu@0");
        t.property("device_type", b"cpu\0");
        t.property("compatible", b"arm,armv8\0");
        t.property("reg", &0u32.to_be_bytes());
        t.end();
        t.end();
        t.node("uart@9000000");
        t.property("compatible", b"arm,pl011\0arm,primecell\0");
        t.property("reg", &[UART.to_be_bytes(), 0x1000u64.to_be_bytes()].concat());
        t.cells("interrupts", &[0, 1, 4]);
        t.property("clock-frequency", &24_000_000u32.to_be_bytes());
        t.end();
        t.interrupt_controller();
        t.node("timer");
        t.property("compatible", b"arm,armv8-timer\0");
        t.cells("interrupts", &[1, 13, 4, 1, 14, 4, 1, 11, 4, 1, 10, 4]);
        t.property("always-on", &[]);
        t.end();
        t.pci_host();
        t.end();
        let tree = t.finish();
        let dt = off.checked_sub(tree.len()).ok_or(Fault::Image)? & !7;
        if dt < minimum {
            return Err(Fault::Image);
        }
        self.ram[off..off + initrd.len()].copy_from_slice(initrd);
        self.ram[dt..dt + tree.len()].copy_from_slice(&tree);
        self.cpu.regs[0] = self.base + dt as u64;
        Ok(())
    }
}

#[cfg(test)]
#[path = "boot_tree_tests.rs"]
mod tests;
