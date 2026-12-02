//! **For developers:** what a console has at one moment, by names, so that two runs can be compared, and a way to stop where the
//! game's boot code (IPL3) jumps to the game.
//!
//! A [`Snapshot`] has values, so that they can be compared. **A tool shows only where two differ:** a register's name, or a range of a
//! memory with its two hashes. It never shows a value of a register, of RDRAM, the ROM, IMEM, DMEM or the PIF, or an instruction.

use super::Console;
use crate::{
    parts::{Kept, Processor, Rdp, Rsp},
    time::PROCESSOR,
};
use forge_state::{StateIo, Stateful};

/// What a console has at one moment. `registers` are compared by value, and `memories` by hashes of their parts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The processor's cycle.
    pub cycle: u64,
    /// Each register by its name: the processor's, COP0's and COP1's, the RCP's, RDRAM's chips', and the PIF's flags.
    pub registers: Vec<(String, u64)>,
    /// Each memory and each part that is only compared as bytes, by its name: `rdram`, `dmem`, `imem`, `pif_ram`, the processor's
    /// caches and TLB, and the saved state of each device.
    pub memories: Vec<(String, Vec<u8>)>,
}

/// The general registers' names, as MIPS's convention has them.
pub const GENERAL: [&str; 32] = [
    "zero", "at", "v0", "v1", "a0", "a1", "a2", "a3", "t0", "t1", "t2", "t3", "t4", "t5", "t6",
    "t7", "s0", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "t8", "t9", "k0", "k1", "gp", "sp", "s8",
    "ra",
];

/// COP0's registers, by their numbers (NEC's manual, chapter 5). Those without a name are reserved.
const COP0: [&str; 32] = [
    "Index", "Random", "EntryLo0", "EntryLo1", "Context", "PageMask", "Wired", "cop0_7",
    "BadVAddr", "Count", "EntryHi", "Compare", "Status", "Cause", "EPC", "PRId", "Config",
    "LLAddr", "WatchLo", "WatchHi", "XContext", "cop0_21", "cop0_22", "cop0_23", "cop0_24",
    "cop0_25", "PErr", "CacheErr", "TagLo", "TagHi", "ErrorEPC", "cop0_31",
];

/// The RCP's registers, by their addresses and names (n64brew: MIPS Interface, Video Interface, Audio Interface, Parallel Interface,
/// RDRAM Interface, Serial Interface, and Reality Display Processor/Interface).
const RCP: &[(u32, &str)] = &[
    (0x0410_0000, "DPC_START"),
    (0x0410_0004, "DPC_END"),
    (0x0410_0008, "DPC_CURRENT"),
    (0x0410_000C, "DPC_STATUS"),
    (0x0410_0010, "DPC_CLOCK"),
    (0x0410_0014, "DPC_BUFBUSY"),
    (0x0410_0018, "DPC_PIPEBUSY"),
    (0x0410_001C, "DPC_TMEM"),
    (0x0430_0000, "MI_MODE"),
    (0x0430_0004, "MI_VERSION"),
    (0x0430_0008, "MI_INTERRUPT"),
    (0x0430_000C, "MI_MASK"),
    (0x0440_0000, "VI_CTRL"),
    (0x0440_0004, "VI_ORIGIN"),
    (0x0440_0008, "VI_WIDTH"),
    (0x0440_000C, "VI_V_INTR"),
    (0x0440_0010, "VI_V_CURRENT"),
    (0x0440_0014, "VI_BURST"),
    (0x0440_0018, "VI_V_TOTAL"),
    (0x0440_001C, "VI_H_TOTAL"),
    (0x0440_0020, "VI_H_TOTAL_LEAP"),
    (0x0440_0024, "VI_H_VIDEO"),
    (0x0440_0028, "VI_V_VIDEO"),
    (0x0440_002C, "VI_V_BURST"),
    (0x0440_0030, "VI_X_SCALE"),
    (0x0440_0034, "VI_Y_SCALE"),
    (0x0440_0038, "VI_TEST_ADDR"),
    (0x0440_003C, "VI_STAGED_DATA"),
    (0x0450_0000, "AI_DRAM_ADDR"),
    (0x0450_0004, "AI_LENGTH"),
    (0x0450_0008, "AI_CONTROL"),
    (0x0450_000C, "AI_STATUS"),
    (0x0450_0010, "AI_DACRATE"),
    (0x0450_0014, "AI_BITRATE"),
    (0x0460_0000, "PI_DRAM_ADDR"),
    (0x0460_0004, "PI_CART_ADDR"),
    (0x0460_0008, "PI_RD_LEN"),
    (0x0460_000C, "PI_WR_LEN"),
    (0x0460_0010, "PI_STATUS"),
    (0x0460_0014, "PI_BSD_DOM1_LAT"),
    (0x0460_0018, "PI_BSD_DOM1_PWD"),
    (0x0460_001C, "PI_BSD_DOM1_PGS"),
    (0x0460_0020, "PI_BSD_DOM1_RLS"),
    (0x0460_0024, "PI_BSD_DOM2_LAT"),
    (0x0460_0028, "PI_BSD_DOM2_PWD"),
    (0x0460_002C, "PI_BSD_DOM2_PGS"),
    (0x0460_0030, "PI_BSD_DOM2_RLS"),
    (0x0470_0000, "RI_MODE"),
    (0x0470_0004, "RI_CONFIG"),
    (0x0470_0008, "RI_CURRENT_LOAD"),
    (0x0470_000C, "RI_SELECT"),
    (0x0470_0010, "RI_REFRESH"),
    (0x0470_0014, "RI_LATENCY"),
    (0x0470_0018, "RI_ERROR"),
    (0x0470_001C, "RI_BANK_STATUS"),
    (0x0480_0000, "SI_DRAM_ADDR"),
    (0x0480_0004, "SI_PIF_AD_RD64B"),
    (0x0480_0010, "SI_PIF_AD_WR64B"),
    (0x0480_0018, "SI_STATUS"),
];

/// The RSP's registers (n64brew, Reality Signal Processor/Interface).
const SP: &[(u32, &str)] = &[
    (0x0404_0000, "SP_DMA_SPADDR"),
    (0x0404_0004, "SP_DMA_RAMADDR"),
    (0x0404_0008, "SP_DMA_RDLEN"),
    (0x0404_000C, "SP_DMA_WRLEN"),
    (0x0404_0010, "SP_STATUS"),
    (0x0404_0014, "SP_DMA_FULL"),
    (0x0404_0018, "SP_DMA_BUSY"),
    (0x0404_001C, "SP_SEMAPHORE"),
    (0x0408_0000, "SP_PC"),
];

/// The names of an RDRAM chip's fields, as the model keeps them.
const CHIP: [&str; 6] = ["DeviceId", "Delay", "Mode", "RefRow", "RasInterval", "AddressSelect"];

fn state_bytes(save: impl FnOnce(&mut StateIo)) -> Vec<u8> {
    let mut io = StateIo::save();
    save(&mut io);
    io.into_bytes()
}

impl Console {
    /// **For developers:** runs until the processor's next instruction is at the game's entry, by the rule of n64brew's CIC-NUS for its
    /// chip ([`n64_pif::boot::entry`]), and gives whether it got there before `cycles`. It runs one instruction at a time until then.
    /// Everything else is brought up to the processor's time, so that a [`Console::snapshot`] is of that moment. A console that is
    /// already there (our own start) stays as it is.
    pub fn run_to_entry(&mut self, cycles: u64) -> bool {
        let machine = &mut self.machine;
        let entry = n64_pif::boot::entry(self.cic.0, &self.header);
        machine.processor.stop_at = vec![entry as u32 & 0x1FFF_FFFF];
        machine.processor.arrived = machine.processor.at_stop();
        if machine.processor.arrived {
            // Our own start: the RCP comes up to where the processor begins
            machine.bus.advance(machine.processor.processor.now() * PROCESSOR);
            machine.for_processor();
        }
        while !machine.processor.arrived && machine.processor.processor.now() < cycles {
            let before = machine.processor.processor.now();
            machine.processor.run(&mut machine.bus);
            if machine.processor.arrived {
                machine.bus.advance(machine.processor.processor.now() * PROCESSOR);
                break;
            }
            let next = machine.bus.rcp.events.next();
            machine.bus.advance(next);
            machine.for_processor();
            if machine.processor.processor.now() == before && machine.bus.rcp.events.next() == next
            {
                // It cannot go on: it is frozen or has stopped for good
                break;
            }
        }
        machine.processor.stop_at.clear();
        machine.bus.catch_up();
        machine.processor.arrived
    }

    /// **For developers:** which chips' rule for the game's entry (n64brew's CIC-NUS, [`n64_pif::boot::entry`]) gives the address of the
    /// processor's next instruction. It says nothing of the address itself, which is the game's.
    #[must_use]
    pub fn entry_rules(&self) -> Vec<&'static str> {
        use n64_pif::boot::{Cic, Region, entry};
        let pc = self.machine.processor.processor.pc();
        [Cic::C6102, Cic::C6103, Cic::C6105, Cic::C6106, Cic::C7102, Cic::C6101]
            .into_iter()
            .filter(|&cic| entry(cic, &self.header) & 0x1FFF_FFFF == pc & 0x1FFF_FFFF)
            .map(|cic| cic.name(Region::Ntsc))
            .collect()
    }

    /// **For developers:** where the processor's next instruction is, by kind only: the segment (`kseg0`, `kseg1`, or `mapped`) and what is
    /// there (`rdram`, `rsp`, `cartridge`, or `other`).
    #[must_use]
    pub fn pc_place(&self) -> (&'static str, &'static str) {
        let pc = self.machine.processor.processor.pc();
        let segment = match pc {
            0xFFFF_FFFF_8000_0000..0xFFFF_FFFF_A000_0000 => "kseg0",
            0xFFFF_FFFF_A000_0000..0xFFFF_FFFF_C000_0000 => "kseg1",
            _ => "mapped",
        };
        let physical = pc as u32 & 0x1FFF_FFFF;
        let place = match physical {
            0..0x03F0_0000 => "rdram",
            0x0400_0000..0x0400_2000 => "rsp",
            0x1000_0000..0x1FC0_0000 => "cartridge",
            _ => "other",
        };
        (segment, place)
    }

    /// **For developers:** what the console has now, to compare it with another run. See the module's page for what a tool may show of it.
    pub fn snapshot(&mut self) -> Snapshot {
        self.machine.bus.catch_up();
        self.machine.bus.rcp.memory.finish();
        let cpu = &self.machine.processor.processor;
        let mut registers = Vec::new();
        let mut named = |name: &str, value: u64| registers.push((name.to_string(), value));
        named("pc", cpu.pc());
        for (number, name) in GENERAL.iter().enumerate().skip(1) {
            named(name, cpu.register(number));
        }
        let (hi, lo) = cpu.hi_lo();
        named("hi", hi);
        named("lo", lo);
        for (number, name) in COP0.iter().enumerate() {
            named(&format!("cop0 {name}"), cpu.system(number));
        }
        for number in 0..32 {
            named(&format!("cop1 f{number}"), cpu.float(number));
        }
        named("cop1 FCR31", u64::from(cpu.float_control()));
        named("cpu stopped", u64::from(cpu.is_stopped()));
        let mut memories: Vec<(String, Vec<u8>)> = cpu
            .inner_states()
            .into_iter()
            .map(|(name, bytes)| (format!("cpu {name}"), bytes))
            .collect();

        let bus = &mut self.machine.bus;
        let cycle = bus.rcp.cycle();
        for &(address, name) in RCP {
            named(name, u64::from(bus.rcp.read_register(address)));
        }
        // A copy, as reading the semaphore sets it
        let mut rsp = bus.rsp.clone();
        for &(address, name) in SP {
            named(name, u64::from(Rsp::read(&mut rsp, cycle, address, &mut bus.rcp)));
        }
        let mut rsp_memories = vec![0; 0x2000];
        let words = rsp_memories.as_chunks_mut::<4>().0.iter_mut();
        for (bytes, address) in words.zip((0x0400_0000..).step_by(4)) {
            *bytes = Rsp::read(&mut rsp, cycle, address, &mut bus.rcp).to_be_bytes();
        }
        let imem = rsp_memories.split_off(0x1000);
        memories.push(("dmem".into(), rsp_memories));
        memories.push(("imem".into(), imem));
        for (at, chip) in bus.rcp.devices.bank.chips.fields().iter().enumerate() {
            for (name, value) in CHIP.iter().zip(chip) {
                named(&format!("rdram_chip {at} {name}"), u64::from(*value));
            }
        }
        let pif = &bus.rcp.pif;
        named("pif boot_ended", u64::from(pif.boot_ended()));
        named("pif frozen", u64::from(pif.frozen()));
        let pif_ram: Vec<u8> =
            (0x7C0..0x800).step_by(4).flat_map(|at| pif.read_word(0, at).to_be_bytes()).collect();
        memories.push(("pif_ram".into(), pif_ram));

        let rcp = &mut bus.rcp;
        let devices = &mut rcp.devices;
        memories.push(("state mi".into(), state_bytes(|io| devices.mi.state(io))));
        memories.push(("state vi".into(), state_bytes(|io| devices.vi.state(io))));
        memories.push(("state ai".into(), state_bytes(|io| devices.ai.state(io))));
        memories.push(("state pi".into(), state_bytes(|io| devices.pi.state(io))));
        memories.push(("state si".into(), state_bytes(|io| devices.si.state(io))));
        memories.push(("state dpc".into(), state_bytes(|io| devices.dpc.state(io))));
        memories.push(("state rdram".into(), state_bytes(|io| devices.bank.state(io))));
        memories.push(("state pif".into(), state_bytes(|io| rcp.pif.save(io))));
        memories.push(("state cartridge".into(), state_bytes(|io| rcp.cartridge.save(io))));
        memories.push(("state rsp".into(), state_bytes(|io| bus.rsp.save(io))));
        memories.push(("rdram".into(), bus.rcp.memory.rdp.bytes().to_vec()));
        let size = bus.rcp.memory.size();
        let ninth = (0..size).step_by(4).map(|word| bus.rcp.memory.rdp.ninth(word)).collect();
        memories.push(("rdram_ninth_bits".into(), ninth));
        Snapshot { cycle: self.cycle(), registers, memories }
    }
}
