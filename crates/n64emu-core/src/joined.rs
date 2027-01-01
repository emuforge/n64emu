//! **The real parts, each behind its trait in [`crate::parts`],** and how a console is made of them. The RDP is `n64-rdp`
//! ([`RealRdp`]). The trials that find the security chip use [`NoRdp`], and so do the core's own tests that are not about the RDP, so that
//! they need no GPU.

use std::{marker::PhantomData, sync::Arc};

use forge_state::{StateIo, Stateful};
use n64_cart::{Cart, EepromSetup, FlashChip, Rom, SaveKind, open_bus};
use n64_pif::{
    ClockSetup, Eeprom, MemoryPak, Outside,
    boot::{self, Begin, ChosenBy, Cic, KeptCic, OwnStart},
};
use n64_rsp::Rsp as RealRsp;
use n64_vr4300::Vr4300;

pub use n64_pif::boot::Unknown;

#[cfg(not(target_arch = "wasm32"))]
use crate::real_rdp::{self, RealRdp};
use crate::{
    BUTTONS, Counter, Graphics, Options, Pad, Pak, Region, StartError,
    bus::{self, Bus},
    console::Save,
    machine::Set,
    no_rdp::NoRdp,
    parts::{
        self, Boot, Cartridge, OwnBoot, Parts, Pif, PifEvent, Processor, Rdp, Rsp, RspBus,
        RspCounts,
    },
    pi::Domain,
    rcp::Rcp,
    settings::{CIC, OWN_START, SAVE},
    timing, trial,
};

/// A console made of the real parts, with this RDP.
pub(crate) struct Real<D>(PhantomData<D>);

impl<D: Rdp> Parts for Real<D> {
    type Processor = Cpu;
    type Rsp = KeptRsp;
    type Rdp = D;
    type Cartridge = Cart;
    type Pif = n64_pif::Pif;
}

/// The one that a front end gets.
#[cfg(all(not(test), not(target_arch = "wasm32")))]
pub(crate) type Joined = Real<RealRdp>;
/// On `wasm32`, the console uses the zero-import `"N64R"` packet RDP for WebGPU / WebGL2 hosts.
#[cfg(all(not(test), target_arch = "wasm32"))]
pub(crate) type Joined = Real<crate::packet_rdp::PacketRdp>;
/// **The core's own tests have the stand-in,** so that they need no GPU. Those of the real RDP make it with [`start`] themselves.
#[cfg(test)]
pub(crate) type Joined = Real<NoRdp>;

/// An RDP that a console can be made with.
pub(crate) trait MadeRdp: Rdp + Sized {
    /// It is made with this much memory, on the GPU that the option names.
    fn make(graphics: &Graphics, size: u32) -> Result<Self, String>;
}

impl MadeRdp for NoRdp {
    fn make(_: &Graphics, size: u32) -> Result<Self, String> {
        Ok(Self::new(size))
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl MadeRdp for RealRdp {
    fn make(graphics: &Graphics, size: u32) -> Result<Self, String> {
        Self::new(real_rdp::open(graphics)?, size)
    }
}

// How a console is made

impl From<boot::Region> for Region {
    fn from(region: boot::Region) -> Self {
        match region {
            boot::Region::Ntsc => Self::Ntsc,
            boot::Region::Pal => Self::Pal,
            boot::Region::Mpal => Self::Mpal,
        }
    }
}

impl From<Region> for boot::Region {
    fn from(region: Region) -> Self {
        match region {
            Region::Ntsc => Self::Ntsc,
            Region::Pal => Self::Pal,
            Region::Mpal => Self::Mpal,
        }
    }
}

/// What `n64-cart` says of the EEPROM, for `n64-pif`.
fn eeprom(setup: EepromSetup) -> Eeprom {
    match setup {
        EepromSetup::Auto => Eeprom::Auto,
        EepromSetup::Nothing => Eeprom::Nothing,
        EepromSetup::K4 => Eeprom::K4,
        EepromSetup::K16 => Eeprom::K16,
    }
}

/// What `n64-pif` found out about the EEPROM, for `n64-cart`.
fn found(found: n64_pif::EepromFound) -> n64_cart::EepromFound {
    let n64_pif::EepromFound { used, large, written } = found;
    n64_cart::EepromFound { used, large, written }
}

/// The state in which the game's boot code begins.
pub(crate) fn boot(begin: &Begin) -> Boot {
    let mut rsp: Box<[u8; 0x2000]> = vec![0; 0x2000].into_boxed_slice().try_into().unwrap();
    rsp[..0x1000].copy_from_slice(&begin.dmem);
    rsp[0x1000..].copy_from_slice(&begin.imem);
    let boot::PiSettings { latency, pulse, page, release } = begin.pi;
    Boot {
        start: parts::Start { pc: begin.pc, registers: begin.registers, cop0: begin.cop0, wait: 0 },
        rsp,
        domain: Domain { latency, pulse, page, release },
        own: None,
    }
}

/// The state in which the game begins with our own start. What is copied from past the ROM's end is 0.
pub(crate) fn own_boot(own: &OwnStart, rom: &[u8]) -> Boot {
    let mut rsp: Box<[u8; 0x2000]> = vec![0; 0x2000].into_boxed_slice().try_into().unwrap();
    rsp[..0x1000].copy_from_slice(&own.dmem);
    rsp[0x1000..].copy_from_slice(&own.imem);
    let boot::PiSettings { latency, pulse, page, release } = own.pi;
    let mut copy = vec![0; own.copy_length];
    let from = rom.get(own.copy_from..).unwrap_or(&[]);
    let length = from.len().min(copy.len());
    copy[..length].copy_from_slice(&from[..length]);
    Boot {
        start: parts::Start {
            pc: own.entry,
            registers: own.registers,
            cop0: own.cop0,
            wait: own.wait,
        },
        rsp,
        domain: Domain { latency, pulse, page, release },
        own: Some(Arc::new(OwnBoot {
            copy,
            copy_to: own.copy_to,
            words: own.words.clone(),
            rdram: own.rdram,
            mi_repeat: own.mi_repeat,
            pi_addresses: own.pi_addresses,
            rsp_scalar: own.rsp_scalar.clone(),
            rsp_vector: own.rsp_vector.clone(),
        })),
    }
}

/// What [`start`] gives.
pub(crate) struct Start<D: Rdp = <Joined as Parts>::Rdp> {
    pub(crate) set: Set<Real<D>>,
    pub(crate) cic: Cic,
    pub(crate) by: ChosenBy,
    pub(crate) kept: Option<KeptCic>,
    /// The game's first 64 bytes, for developers.
    pub(crate) header: [u8; 64],
    /// It begins with our own start, and not with its own boot code.
    pub(crate) own: bool,
}

/// Opens a game, reads what was kept, opens the GPU, finds out which security chip it has, and makes the parts.
pub(crate) fn start(game: &[u8], options: &Options) -> Result<Start, StartError> {
    start_with(game, options)
}

/// The same, with this RDP.
pub(crate) fn start_with<D: MadeRdp>(
    game: &[u8],
    options: &Options,
) -> Result<Start<D>, StartError> {
    let rom = Rom::from_file(game.to_vec()).map_err(|why| StartError::Game(why.0))?;
    let rom = Arc::new(rom);
    let region = options.region().unwrap_or_else(|| boot::Region::auto(rom.region_letter()).into());
    let size = options.memory();

    // All of the save is read before anything is done with it
    let save = options.battery.as_deref().map(Save::read).transpose().map_err(StartError::Save)?;
    let mut cartridge = Cart::new(rom.clone());
    let mut pif = n64_pif::Pif::new();
    if let Some(save) = &save {
        cartridge.load_battery(&save.cartridge).map_err(StartError::Save)?;
        pif.load_battery(&save.joybus).map_err(StartError::Save)?;
    }
    // Before the trials, which can take seconds, so that a GPU that cannot be used is said at once
    let rdp = D::make(&options.graphics, size).map_err(StartError::Graphics)?;
    cartridge.set_choice(save_kind(options.value(SAVE)));
    let setup = n64_cart::setup(&cartridge, found(pif.eeprom_found()));

    let setting = cic(options.value(CIC));
    let before = save.and_then(|save| save.cic);
    // A game without an id has nothing to compare what was kept with
    let usable = before.as_ref().filter(|_| !options.game.is_empty());
    let choice = boot::choose(setting, &options.game, usable, |cic| {
        trial::run(&rom, cic, region, size, &options.unknown).0
    });
    let new = choice.to_keep(&options.game).filter(|_| !options.game.is_empty());
    let kept = new.or(before);

    let begin = |reset| boot::begin(choice.cic, region.into(), reset, rom.data(), &options.unknown);
    let begins = begin(false);
    let own = match options.value(OWN_START) {
        0 => false,
        2 => true,
        _ => choice.cic == Cic::C6105,
    };
    let start = |reset| {
        if own {
            let mut start = boot::own_start(
                choice.cic,
                region.into(),
                reset,
                rom.data(),
                size,
                &options.unknown,
            );
            start.wait = options.own_start_wait.unwrap_or(start.wait);
            for (name, value) in &options.own_start_tries {
                start.try_value(name, *value);
            }
            own_boot(&start, rom.data())
        } else {
            boot(&begin(reset))
        }
    };
    let has_clock = rom.homebrew().is_some_and(|homebrew| homebrew.clock);
    cartridge.power_on(setup.parallel, FlashChip::default());
    pif.power_on(n64_pif::PowerOn {
        cic: choice.cic,
        eeprom: eeprom(setup.eeprom),
        clock: if has_clock { ClockSetup::Present } else { ClockSetup::Auto },
        time: options.power_on.time.map(|time| n64_pif::LocalTime(time.0)),
        ram: begins.pif_ram,
    });
    let set = Set {
        processor: Cpu::default(),
        rsp: new_rsp(),
        rdp,
        cartridge,
        pif,
        region,
        size,
        fill: options.power_on.ram_fill,
        boot: start(false),
        reset: start(true),
    };
    let header = std::array::from_fn(|n| rom.data().get(n).copied().unwrap_or(0));
    Ok(Start { set, cic: choice.cic, by: choice.by, kept, header, own })
}

/// What the setting for saves chooses, if anything.
fn save_kind(value: usize) -> Option<SaveKind> {
    let kinds = [
        SaveKind::Nothing,
        SaveKind::Eeprom4k,
        SaveKind::Eeprom16k,
        SaveKind::Sram,
        SaveKind::Flash,
    ];
    value.checked_sub(1).and_then(|at| kinds.get(at).copied())
}

/// The same for the security chip.
fn cic(value: usize) -> Option<Cic> {
    let kinds = [Cic::C6102, Cic::C6103, Cic::C6105, Cic::C6106, Cic::C6101, Cic::C7102];
    value.checked_sub(1).and_then(|at| kinds.get(at).copied())
}

// The processor

/// The processor, which the PIF can stop for good.
#[derive(Debug)]
pub(crate) struct Cpu {
    pub(crate) processor: Box<Vr4300>,
    /// Optional fast HLE direct-RDRAM dynarec (active when `cpu_hle` setting is on, in no saved state).
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fastmem: Option<n64_vr4300_jit::FastmemJit>,
    /// Portable direct-RDRAM fast HLE interpreter (used on hosts without a native dynarec, e.g. `wasm32`).
    pub(crate) fast_hle: bool,
    /// Optional instruction-level lockstep verification for `fast_hle` (dev only; first error stops).
    pub(crate) fast_hle_lockstep: bool,
    /// First divergence reported by `fast_hle_lockstep`.
    pub(crate) fast_hle_lockstep_error: Option<String>,
    /// Counter-factor cycles per instruction for the portable fast HLE interpreter (default `2`).
    pub(crate) count_per_op: u32,
    frozen: bool,
    /// **For developers:** the exceptions that it took, while this is there. It is in no state.
    pub(crate) watch: Option<Vec<Exception>>,
    /// **For developers:** each change of Status while exceptions are watched: the cycle, the address of the instruction and the new value.
    pub(crate) statuses: Vec<(u64, u64, u64)>,
    /// **For developers:** it stops as soon as its next instruction is at one of these physical addresses, through KSEG0 or KSEG1, and
    /// notes it in `arrived`. It is in no state.
    pub(crate) stop_at: Vec<u32>,
    pub(crate) arrived: bool,
}

impl Default for Cpu {
    fn default() -> Self {
        Self {
            processor: Box::new(Vr4300::new()),
            #[cfg(not(target_arch = "wasm32"))]
            fastmem: None,
            fast_hle: false,
            fast_hle_lockstep: false,
            fast_hle_lockstep_error: None,
            count_per_op: 2,
            frozen: false,
            watch: None,
            statuses: Vec::new(),
            stop_at: Vec::new(),
            arrived: false,
        }
    }
}

/// Where the processor goes for an exception: with BEV 0 and 1, at 0, 80h and 180h, and the reset's and the NMI's vector (NEC's manual, 6.4).
fn is_vector(pc: u64) -> bool {
    let reset = 0xFFFF_FFFF_BFC0_0000;
    let bases = [0xFFFF_FFFF_8000_0000, 0xFFFF_FFFF_BFC0_0200];
    pc == reset || bases.iter().any(|&base| [0, 0x80, 0x180].iter().any(|&at| pc == base + at))
}

/// The names of Cause's exception codes (NEC's manual, the table of Cause's ExcCode).
fn code_name(code: u8) -> &'static str {
    match code {
        0 => "Int",
        1 => "Mod",
        2 => "TLBL",
        3 => "TLBS",
        4 => "AdEL",
        5 => "AdES",
        6 => "IBE",
        7 => "DBE",
        8 => "Sys",
        9 => "Bp",
        10 => "RI",
        11 => "CpU",
        12 => "Ov",
        13 => "Tr",
        15 => "FPE",
        23 => "WATCH",
        _ => "reserved",
    }
}

impl Cpu {
    /// Whether its next instruction is at one of [`Cpu::stop_at`].
    pub(crate) fn at_stop(&self) -> bool {
        let pc = self.processor.pc();
        let direct = (0xFFFF_FFFF_8000_0000..0xFFFF_FFFF_C000_0000).contains(&pc);
        direct && self.stop_at.contains(&(pc as u32 & 0x1FFF_FFFF))
    }

    /// What the processor's own registers say of an exception that it has just taken.
    fn exception(&self) -> Exception {
        use n64_vr4300::register::{BAD_VADDR, CAUSE, EPC, ERROR_EPC, STATUS};
        let processor = &self.processor;
        let (cause, status) = (processor.system(CAUSE), processor.system(STATUS));
        let vector = processor.pc();
        let code = (cause >> 2 & 0x1F) as u8;
        // The reset's vector is for an NMI here, which has its address in ErrorEPC
        let nmi = vector == 0xFFFF_FFFF_BFC0_0000;
        let addressed = matches!(code, 1..=5);
        Exception {
            cycle: processor.now(),
            vector,
            code: if nmi { None } else { Some(code) },
            name: if nmi { "NMI" } else { code_name(code) },
            epc: processor.system(if nmi { ERROR_EPC } else { EPC }),
            bad_vaddr: (addressed && !nmi).then(|| processor.system(BAD_VADDR)),
            delay_slot: cause >> 31 & 1 != 0,
            pins: (cause >> 8) as u8,
            ie: status & 1 != 0,
            exl: status & 2 != 0,
            erl: status & 4 != 0,
            bev: status >> 22 & 1 != 0,
            coprocessor: (cause >> 28 & 3) as u8,
            usable: (status >> 28 & 0xF) as u8,
        }
    }

    /// Runs one instruction at a time, and notes each time that it goes to an exception's vector from elsewhere. **How a run is cut makes no
    /// difference** to the processor, so this changes nothing but the speed.
    fn run_watched<P: Parts>(&mut self, bus: &mut Bus<P>) {
        loop {
            let (before, pc, now) =
                (self.processor.instructions(), self.processor.pc(), self.processor.now());
            let status = self.processor.system(n64_vr4300::register::STATUS);
            self.processor.run(bus, now + 1);
            let changed = self.processor.system(n64_vr4300::register::STATUS);
            if changed != status && self.statuses.len() < 1000 {
                self.statuses.push((self.processor.now(), pc, changed));
            }
            let went =
                self.processor.pc() != pc && is_vector(self.processor.pc()) && !is_vector(pc);
            if went {
                let exception = self.exception();
                if let Some(watch) = self.watch.as_mut().filter(|watch| watch.len() < 1000) {
                    watch.push(exception);
                }
            }
            if !self.stop_at.is_empty() && self.at_stop() {
                self.arrived = true;
                return;
            }
            let progress = self.processor.instructions() != before || self.processor.now() != now;
            if !progress || self.processor.now() >= bus.stop_at() {
                return;
            }
        }
    }
}

/// An exception that the processor took, as its own registers say. **There is nothing of the memory in it.**
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exception {
    /// The processor's cycle when it was at the vector.
    pub cycle: u64,
    /// The vector's address.
    pub vector: u64,
    /// Cause's ExcCode, or none for an NMI.
    pub code: Option<u8>,
    /// Its name, as NEC's manual has it.
    pub name: &'static str,
    /// EPC, or ErrorEPC for an NMI: where the processor was.
    pub epc: u64,
    /// BadVAddr, for the exceptions of addresses and the TLB.
    pub bad_vaddr: Option<u64>,
    /// Cause's BD: it was in the slot after a branch.
    pub delay_slot: bool,
    /// Cause's interrupt pins IP7 to IP0.
    pub pins: u8,
    /// Status's IE after it.
    pub ie: bool,
    /// Status's EXL after it.
    pub exl: bool,
    /// Status's ERL after it.
    pub erl: bool,
    /// Status's BEV after it.
    pub bev: bool,
    /// Cause's CE: the coprocessor of a Coprocessor Unusable exception.
    pub coprocessor: u8,
    /// Status's CU3 to CU0, with CU0 in bit 0.
    pub usable: u8,
}

/// Saved processor state read before replacing [`Cpu`] on `load_state`.
pub(crate) struct ReadCpu {
    processor: Box<Vr4300>,
    frozen: bool,
}

impl parts::Kept for Cpu {
    type Read = ReadCpu;
    fn save(&mut self, io: &mut StateIo) {
        self.processor.state(io);
        io.section(*b"HALT", 1, |io, _| self.frozen.state(io));
    }
    fn read_state(&self, io: &mut StateIo) -> ReadCpu {
        let mut processor = self.processor.clone();
        let mut frozen = self.frozen;
        processor.state(io);
        io.section(*b"HALT", 1, |io, _| frozen.state(io));
        ReadCpu { processor, frozen }
    }
    fn replace(&mut self, read: ReadCpu) -> Result<(), String> {
        self.processor = read.processor;
        self.frozen = read.frozen;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(fastmem) = self.fastmem.as_mut() {
            fastmem.forget();
        }
        Ok(())
    }
}

impl<P: Parts> Processor<P> for Cpu {
    /// **Guess:** an NMI leaves the processor as a soft reset does, with what the boot before the game's own code then
    /// changes. That code is not run here.
    fn start(&mut self, start: &parts::Start, nmi: bool) {
        if nmi {
            self.processor.soft_reset();
        }
        for (number, &value) in start.registers.iter().enumerate() {
            self.processor.set_register(number, value);
        }
        for (number, value) in start.cop0.iter().enumerate() {
            if let Some(value) = *value {
                self.processor.set_system(number, value);
            }
        }
        // A value for Status keeps the mark of a soft reset (SR, NEC's manual 6.4.5)
        if nmi {
            let status = n64_vr4300::register::STATUS;
            self.processor.set_system(status, self.processor.system(status) | 1 << 20);
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(fastmem) = self.fastmem.as_mut() {
            fastmem.forget();
        }
        self.processor.set_pc(start.pc);
        self.processor.wait_until(self.processor.now() + start.wait);
    }

    fn run(&mut self, bus: &mut Bus<P>) {
        if self.frozen {
            return;
        }
        if self.watch.is_some() || !self.stop_at.is_empty() {
            self.run_watched(bus);
            return;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(fastmem) = self.fastmem.as_mut() {
            fastmem.run(&mut self.processor, bus, u64::MAX);
            return;
        }
        if self.fast_hle {
            if self.fast_hle_lockstep {
                self.processor.run_fast_hle_lockstep(
                    bus,
                    u64::MAX,
                    self.count_per_op,
                    &mut self.fast_hle_lockstep_error,
                );
            } else {
                self.processor.run_fast_hle(bus, u64::MAX, self.count_per_op);
            }
        } else {
            self.processor.run(bus, u64::MAX);
        }
    }

    fn freeze(&mut self) {
        self.frozen = true;
    }
    fn seen(&self, bus: &Bus<P>) -> u32 {
        // The processor changes the pins by itself in a loop that uses the mask
        if self.processor.wait_uses_bus() { bus.raised() } else { bus.interrupts().into() }
    }

    /// The bus gives 5 pins, as Cause has them.
    fn saw(&self, seen: u32) -> bool {
        if self.processor.wait_uses_bus() {
            self.processor.raised() == seen
        } else {
            u32::from(self.processor.pins()) == seen & 0x1F
        }
    }

    fn waits_until(&self) -> Option<u64> {
        if self.frozen || self.watch.is_some() {
            return None;
        }
        self.processor.waits_until()
    }

    fn run_held(&mut self, bus: &mut Bus<P>, seen: u32, stop: u64) {
        debug_assert!(
            stop <= bus.stop_at()
                && Processor::<P>::waits_until(self).is_some_and(|until| stop < until)
        );
        // While it waits, with what it sees as it was
        let raised = self.processor.wait_uses_bus().then_some(seen);
        let pins = seen as u8;
        self.processor.run(&mut Waiting { bus, pins, raised, stop }, u64::MAX);
    }

    fn now(&self) -> u64 {
        self.processor.now()
    }

    /// It is never before the stop, unless it is frozen. How far past it it can be depends on its last access, which can
    /// wait for the PIF.
    fn fits(read: &ReadCpu, at: u64) -> bool {
        read.frozen || (at..at + (1 << 32)).contains(&read.processor.now())
    }
}

impl From<n64_vr4300::Size> for bus::Size {
    fn from(size: n64_vr4300::Size) -> Self {
        match size {
            n64_vr4300::Size::Byte => Self::Byte,
            n64_vr4300::Size::Half => Self::Half,
            n64_vr4300::Size::Word => Self::Word,
            n64_vr4300::Size::Double => Self::Double,
        }
    }
}

const _: () = assert!(bus::NO_ANSWER == n64_vr4300::NO_ANSWER);

impl<P: Parts> n64_vr4300::Bus for Bus<P> {
    fn read(&mut self, at: u64, address: u32, size: n64_vr4300::Size) -> (u64, u32) {
        Self::read(self, at, address, size.into())
    }
    fn write(&mut self, at: u64, address: u32, size: n64_vr4300::Size, value: u64) -> u32 {
        Self::write(self, at, address, size.into(), value)
    }
    fn write_masked(&mut self, at: u64, address: u32, value: u64, mask: u8) -> u32 {
        Self::write_masked(self, at, address, value, mask)
    }
    fn read_line(&mut self, at: u64, address: u32, line: &mut [u32]) -> u32 {
        Self::read_line(self, at, address, line)
    }
    fn write_line(&mut self, at: u64, address: u32, line: &[u32; 4]) -> u32 {
        Self::write_line(self, at, address, line)
    }
    #[inline]
    fn stop_at(&self) -> u64 {
        Self::stop_at(self)
    }
    #[inline]
    fn interrupts(&self) -> u8 {
        Self::interrupts(self)
    }
    fn repeats(&self, address: u32) -> bool {
        Self::repeats(self, address)
    }
    #[inline]
    fn kept(&self) -> u32 {
        self.rcp.devices.mi.mask().into()
    }
    #[inline]
    fn raised(&self) -> u32 {
        Self::raised(self)
    }
    fn pass_stop(&mut self, waiting: bool) -> bool {
        Self::pass_stop(self, waiting)
    }
    fn fastmem_rdram(&mut self) -> Option<(*mut u8, u32)> {
        Self::fastmem_rdram(self)
    }
    fn fastmem_rdram_slice(&mut self) -> Option<&mut [u8]> {
        Self::fastmem_rdram_slice(self)
    }
    fn fastmem_prepare_rdp(&mut self) {
        Self::fastmem_prepare_rdp(self);
    }
    fn fastmem_rdp_write_mask(&self) -> u64 {
        Self::fastmem_rdp_write_mask(self)
    }
    fn fastmem_prepare_rdp_range(&mut self, phys: u32, len: u32, write: bool) {
        Self::fastmem_prepare_rdp_range(self, phys, len, write);
    }
    fn fastmem_rdp_changes(&self) -> u64 {
        Self::fastmem_rdp_changes(self)
    }
    fn fastmem_rdp_writes(&self, phys: u32, len: u32) -> bool {
        Self::fastmem_rdp_writes(self, phys, len)
    }
    fn fastmem_is_steady(&self, at: u64, phys: u32) -> bool {
        Self::fastmem_is_steady(self, at, phys)
    }
    fn fastmem_is_apart(&self, phys: u32, write: bool) -> bool {
        Self::fastmem_is_apart(self, phys, write)
    }
    fn fastmem_commit_dirty(&mut self, dirty_pages: &mut [u64; 32]) {
        Self::fastmem_commit_dirty(self, dirty_pages);
    }
    fn fastmem_take_dma_dirty(&mut self) -> Option<[u64; 32]> {
        Self::fastmem_take_dma_dirty(self)
    }
}

/// **The bus as it was,** for a processor that waits and catches up: its pins and its stop are those of an earlier time. It is only used
/// where the processor makes no access but to MI_INTERRUPT and MI_MASK, as it goes around a loop that waits ([`Processor::run_held`]). Any other access would
/// come too late, so debug builds panic.
struct Waiting<'a, P: Parts> {
    bus: &'a mut Bus<P>,
    /// The interrupt pins, for a loop that does not use the bus.
    pins: u8,
    /// [`Bus::raised`], for one that does.
    raised: Option<u32>,
    stop: u64,
}

impl<P: Parts> n64_vr4300::Bus for Waiting<'_, P> {
    fn read(&mut self, at: u64, address: u32, size: n64_vr4300::Size) -> (u64, u32) {
        let mask = u64::from(self.bus.rcp.devices.mi.mask());
        match (address, self.raised) {
            (bus::MI_INTERRUPT, Some(raised)) => (u64::from(raised as u8), timing::MI_REGISTER),
            (bus::MI_MASK, Some(_)) => (mask, timing::MI_REGISTER),
            _ => {
                debug_assert!(false, "an access while the processor waits");
                n64_vr4300::Bus::read(self.bus, at, address, size)
            }
        }
    }
    fn write(&mut self, at: u64, address: u32, size: n64_vr4300::Size, value: u64) -> u32 {
        if matches!(address, bus::MI_INTERRUPT | bus::MI_MASK) && self.raised.is_some() {
            self.bus.rcp.devices.mi.write(address >> 2 & 3, value as u32);
            return timing::MI_REGISTER;
        }
        debug_assert!(false, "an access while the processor waits");
        n64_vr4300::Bus::write(self.bus, at, address, size, value)
    }
    fn write_masked(&mut self, at: u64, address: u32, value: u64, mask: u8) -> u32 {
        debug_assert!(false, "an access while the processor waits");
        n64_vr4300::Bus::write_masked(self.bus, at, address, value, mask)
    }
    fn read_line(&mut self, at: u64, address: u32, line: &mut [u32]) -> u32 {
        debug_assert!(false, "an access while the processor waits");
        n64_vr4300::Bus::read_line(self.bus, at, address, line)
    }
    fn write_line(&mut self, at: u64, address: u32, line: &[u32; 4]) -> u32 {
        debug_assert!(false, "an access while the processor waits");
        n64_vr4300::Bus::write_line(self.bus, at, address, line)
    }
    fn stop_at(&self) -> u64 {
        self.stop
    }
    fn interrupts(&self) -> u8 {
        self.raised.map_or(self.pins, |raised| {
            let on = raised as u8 & self.bus.rcp.devices.mi.mask() != 0;
            u8::from(on) | u8::from(raised >> 8 != 0) << 2
        })
    }
    fn repeats(&self, address: u32) -> bool {
        self.raised.is_some() && self.bus.repeats(address)
    }
    fn kept(&self) -> u32 {
        self.bus.rcp.devices.mi.mask().into()
    }
    fn raised(&self) -> u32 {
        self.raised.unwrap_or_default()
    }
}

// The RSP

/// HLE graphics task paused because the CPU had `DPC_STATUS.FREEZE` set when the task started.
/// Resumes when the CPU clears `DPC_FREEZE` (matching real F3DEX/F3DEX2 FIFO hardware behavior).
#[derive(Debug)]
struct FrozenGfx {
    done_status: u32,
    sp_delay: u64,
    dp_extra: u64,
    full_sync: bool,
    rdp_words: Vec<u64>,
    rdp_lens: Vec<u8>,
}

/// Pending HLE graphics task shadow captured before LLE RSP runs the same `OSTask`.
#[derive(Debug)]
struct PendingGfxShadow {
    kind: n64_rsp_hle::UcodeKind,
    hle_words: Vec<u64>,
    hle_lens: Vec<u8>,
}

/// Pending HLE audio task shadow captured before LLE RSP runs the same `OSTask`.
#[derive(Debug)]
struct PendingAudioShadow {
    writes: Vec<(u32, Vec<u8>)>,
}

/// **For developers:** per-task zero-drift RSP HLE vs LLE shadow comparator (`--rsp-hle-compare`).
#[derive(Debug, Default)]
pub(crate) struct RspHleCompare {
    pub(crate) hle: n64_rsp_hle::RspHle,
    pub(crate) stats: n64_rsp_hle::compare::CompareStats,
    active_gfx: Option<PendingGfxShadow>,
    active_audio: Option<PendingAudioShadow>,
    /// Display lists that a graphics task gets in place of the game's (`--gfx-probe`).
    pub(crate) probe: Option<n64_rsp_hle::probe::GfxProbe>,
    /// Whether the graphics task that runs now has one, and what our HLE made of it.
    probing: Option<Option<(Vec<u64>, Vec<u8>)>>,
}

impl RspHleCompare {
    pub(crate) fn reset_pending(&mut self) {
        self.hle.reset();
        self.active_gfx = None;
        self.active_audio = None;
    }

    fn finish_audio<P: Parts>(&mut self, bus: &mut Rcp<P>) {
        if let Some(audio) = self.active_audio.take() {
            self.stats.record_audio_task(&audio.writes, |addr, dst| {
                bus.hle_rdram_read(addr, dst);
            });
        }
    }

    fn finish_gfx<P: Parts>(&mut self, bus: &mut Rcp<P>) {
        if let Some(ours) = self.probing.take() {
            bus.run_rdp();
            if let (Some(probe), Some((words, lens))) =
                (self.probe.as_mut(), bus.memory.rdp_tap.as_mut())
            {
                probe.record((words, lens), ours.as_ref().map(|(w, l)| (&w[..], &l[..])));
            }
            self.active_gfx = None;
            return;
        }
        if let Some(gfx) = self.active_gfx.take() {
            bus.run_rdp();
            if let Some((lle_words, lle_lens)) = bus.memory.rdp_tap.as_mut() {
                self.stats.record_gfx_task(
                    gfx.kind,
                    lle_words,
                    lle_lens,
                    &gfx.hle_words,
                    &gfx.hle_lens,
                );
                lle_words.clear();
                lle_lens.clear();
            }
        }
    }

    pub(crate) fn finish_all<P: Parts>(&mut self, rsp_halted: bool, bus: &mut Rcp<P>) {
        if rsp_halted {
            self.finish_audio(bus);
            // Only compare the final graphics task if RSP actually finished it (not mid-task at frame cut).
            self.finish_gfx(bus);
        }
    }
}

/// The real RSP, keeping its attached recompiler and optional HLE engine across [`Kept::replace`].
#[derive(Debug)]
pub(crate) struct KeptRsp {
    pub(crate) rsp: RealRsp,
    /// Optional high-level RSP task executor (audio & graphics microcodes feeding `RealRdp`).
    pub(crate) hle: Option<Box<n64_rsp_hle::RspHle>>,
    /// **For developers:** optional zero-drift shadow comparator (`None` in normal runs).
    pub(crate) compare: Option<Box<RspHleCompare>>,
    /// Pending async `SP_INTR` completion `(at_rcp_cycle, done_status)` for the active HLE task.
    pending_sp: Option<(u64, u32)>,
    /// Pending async `DP_INTR` completion timestamp (independent of subsequent audio HLE tasks).
    pending_dp: Option<u64>,
    /// Whether `pending_dp` should raise `DP_INTR` (`hle_rdp_full_sync`) after flushing commands.
    pending_dp_sync: bool,
    /// Deferred 64-bit RDP command words held until `pending_dp` fires so double-buffered
    /// framebuffers are not overwritten while VI is still scanning out the previous frame.
    pending_dp_words: Vec<u64>,
    /// Command word lengths corresponding to `pending_dp_words`.
    pending_dp_lens: Vec<u8>,
    /// Reusable scratch buffers for `RcpHleBus` to avoid per-task RDP Vec heap allocations.
    scratch_rdp_words: Vec<u64>,
    scratch_rdp_lens: Vec<u8>,
    /// HLE graphics task waiting for the CPU to clear `DPC_FREEZE`.
    frozen_gfx: Option<FrozenGfx>,
    /// Tracks `SP_STATUS_BROKE` (bit 1) after an HLE task finishes, since `SP_STATUS` has no write bit to set it.
    hle_broke: bool,
}

impl KeptRsp {
    pub(crate) fn new(rsp: RealRsp) -> Self {
        Self {
            rsp,
            hle: None,
            compare: None,
            pending_sp: None,
            pending_dp: None,
            pending_dp_sync: false,
            pending_dp_words: Vec::new(),
            pending_dp_lens: Vec::new(),
            scratch_rdp_words: Vec::new(),
            scratch_rdp_lens: Vec::new(),
            frozen_gfx: None,
            hle_broke: false,
        }
    }

    fn flush_pending_dp<P: Parts>(&mut self, bus: &mut Rcp<P>) {
        if !self.pending_dp_lens.is_empty() {
            let mut off = 0usize;
            for &len in &self.pending_dp_lens {
                let n = usize::from(len);
                bus.hle_emit_rdp(&self.pending_dp_words[off..off + n]);
                off += n;
            }
            self.pending_dp_words.clear();
            self.pending_dp_lens.clear();
        }
        if self.pending_dp_sync {
            self.pending_dp_sync = false;
            bus.hle_rdp_full_sync();
        }
    }

    fn flush_pending<P: Parts>(&mut self, at: u64, bus: &mut Rcp<P>) {
        if let Some((sp_at, done_status)) = self.pending_sp
            && at >= sp_at
        {
            self.pending_sp = None;
            self.hle_broke = true;
            self.rsp.write(sp_at, 0x0404_0010, done_status, bus);
        }
        if let Some(dp_at) = self.pending_dp
            && at >= dp_at
        {
            self.pending_dp = None;
            self.flush_pending_dp(bus);
        }
    }

    fn next_pending(&self) -> Option<u64> {
        match (self.pending_sp.map(|(t, _)| t), self.pending_dp) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (Some(a), None) | (None, Some(a)) => Some(a),
            (None, None) => None,
        }
    }
}

impl Clone for KeptRsp {
    fn clone(&self) -> Self {
        Self {
            rsp: self.rsp.clone(),
            hle: None,
            compare: None,
            pending_sp: None,
            pending_dp: None,
            pending_dp_sync: false,
            pending_dp_words: Vec::new(),
            pending_dp_lens: Vec::new(),
            scratch_rdp_words: Vec::new(),
            scratch_rdp_lens: Vec::new(),
            frozen_gfx: None,
            hle_broke: false,
        }
    }
}

impl std::ops::Deref for KeptRsp {
    type Target = RealRsp;
    fn deref(&self) -> &RealRsp {
        &self.rsp
    }
}

impl std::ops::DerefMut for KeptRsp {
    fn deref_mut(&mut self) -> &mut RealRsp {
        &mut self.rsp
    }
}

impl parts::Kept for KeptRsp {
    type Read = RealRsp;
    fn save(&mut self, io: &mut StateIo) {
        self.rsp.state(io);
    }
    fn read_state(&self, io: &mut StateIo) -> RealRsp {
        let mut copy = self.rsp.clone();
        copy.state(io);
        copy
    }
    fn replace(&mut self, mut read: RealRsp) -> Result<(), String> {
        let mut save = StateIo::save();
        read.state(&mut save);
        let mut load = StateIo::load(save.into_bytes());
        self.rsp.state(&mut load);
        if let Some(hle) = self.hle.as_mut() {
            hle.reset();
        }
        if let Some(cmp) = self.compare.as_mut() {
            cmp.reset_pending();
        }
        self.pending_sp = None;
        self.pending_dp = None;
        self.pending_dp_sync = false;
        self.pending_dp_words.clear();
        self.pending_dp_lens.clear();
        self.frozen_gfx = None;
        self.hle_broke = false;
        load.failed().map_or(Ok(()), |why| Err(why.into()))
    }
}

struct RcpHleBus<'a, P: Parts> {
    rcp: &'a mut Rcp<P>,
    full_sync: bool,
    rdp_words: &'a mut Vec<u64>,
    rdp_lens: &'a mut Vec<u8>,
}

impl<P: Parts> n64_rsp_hle::HleBus for RcpHleBus<'_, P> {
    #[inline]
    fn rdram_read(&mut self, addr: u32, dst: &mut [u8]) {
        self.rcp.hle_rdram_read(addr, dst);
    }
    #[inline]
    fn rdram_write(&mut self, addr: u32, src: &[u8]) {
        self.rcp.hle_rdram_write(addr, src);
    }
    #[inline]
    fn emit_rdp(&mut self, words: &[u64]) {
        self.rdp_words.extend_from_slice(words);
        self.rdp_lens.push(words.len() as u8);
    }
    #[inline]
    fn emit_rdp_batch(&mut self, words: &[u64], lens: &[u8]) {
        self.rdp_words.extend_from_slice(words);
        self.rdp_lens.extend_from_slice(lens);
    }
    #[inline]
    fn rdram_slice(&mut self) -> Option<&[u8]> {
        self.rcp.hle_rdram_slice()
    }
    #[inline]
    fn rdp_full_sync(&mut self) {
        self.full_sync = true;
    }
}

/// Read-only RDRAM + shadow write overlay bus for zero-drift `--rsp-hle-compare`.
struct ShadowHleBus<'a, P: Parts> {
    rcp: &'a mut Rcp<P>,
    rdp_words: Vec<u64>,
    rdp_lens: Vec<u8>,
    writes: Vec<(u32, Vec<u8>)>,
}

impl<P: Parts> n64_rsp_hle::HleBus for ShadowHleBus<'_, P> {
    fn rdram_read(&mut self, addr: u32, dst: &mut [u8]) {
        self.rcp.hle_rdram_read(addr, dst);
        // Apply any prior shadow writes from this same task so audio scratch readbacks match real HLE.
        let r_start = addr & 0x00FF_FFFF;
        let r_end = r_start.saturating_add(dst.len() as u32);
        for (w_addr, w_bytes) in &self.writes {
            let w_start = *w_addr & 0x00FF_FFFF;
            let w_end = w_start.saturating_add(w_bytes.len() as u32);
            let lo = r_start.max(w_start);
            let hi = r_end.min(w_end);
            if lo < hi {
                let len = (hi - lo) as usize;
                let dst_off = (lo - r_start) as usize;
                let src_off = (lo - w_start) as usize;
                dst[dst_off..dst_off + len].copy_from_slice(&w_bytes[src_off..src_off + len]);
            }
        }
    }
    fn rdram_write(&mut self, addr: u32, src: &[u8]) {
        self.writes.push((addr & 0x00FF_FFFF, src.to_vec()));
    }
    fn emit_rdp(&mut self, words: &[u64]) {
        self.rdp_words.extend_from_slice(words);
        self.rdp_lens.push(words.len() as u8);
    }
    fn rdp_full_sync(&mut self) {}
}

impl<P: Parts> Rsp<P> for KeptRsp {
    fn place(&self) -> Option<(u16, u64, bool, u64)> {
        if self.status.halted {
            return None;
        }
        let registers = self
            .scalar
            .r
            .iter()
            .fold(0u64, |sum, &r| sum.rotate_left(7) ^ u64::from(r))
            .wrapping_mul(0x9E37_79B9_7F4A_7C15);
        Some((self.scalar.pc, registers, self.dma.is_busy(), self.clock))
    }
    fn own_start(&mut self, own: &OwnBoot) {
        for &(number, value) in &own.rsp_scalar {
            self.rsp.scalar.r[number] = value;
        }
        for &(number, elements) in &own.rsp_vector {
            self.rsp.vector.r[number].0 = elements;
        }
    }
    fn run_to(&mut self, at: u64, bus: &mut Rcp<P>) {
        self.rsp.run_to(at, bus);
        self.flush_pending(at, bus);
        if let Some(cmp) = self.compare.as_mut()
            && cmp.active_audio.is_some()
            && (self.rsp.status() & 1) != 0
        {
            cmp.finish_audio(bus);
        }
    }
    fn clock(&self) -> u64 {
        self.rsp.clock
    }
    fn far_event(&mut self) -> Option<u64> {
        match (self.rsp.far_event(), self.next_pending()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
    fn run_to_signal(&mut self, at: u64, bus: &mut Rcp<P>) -> u64 {
        if let Some(next) = self.next_pending() {
            let to = at.min(next);
            self.rsp.run_to(to, bus);
            self.flush_pending(to, bus);
            return to;
        }
        let stopped = self.rsp.run_to_signal(at, bus);
        if let Some(cmp) = self.compare.as_mut()
            && cmp.active_audio.is_some()
            && (self.rsp.status() & 1) != 0
        {
            cmp.finish_audio(bus);
        }
        stopped
    }
    fn run_to_call(&mut self, at: u64, bus: &mut Rcp<P>) -> u64 {
        if let Some(next) = self.next_pending() {
            let to = at.min(next.saturating_sub(1));
            self.rsp.run_to(to, bus);
            return to;
        }
        self.rsp.run_to_call(at, bus)
    }
    fn mark(&mut self) -> bool {
        if self.pending_sp.is_some() || self.pending_dp.is_some() || self.frozen_gfx.is_some() {
            return false;
        }
        self.rsp.mark();
        true
    }
    fn rewind(&mut self) -> bool {
        self.rsp.rewind()
    }
    fn next_event(&self) -> Option<u64> {
        match (self.rsp.next_event(), self.next_pending()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
    fn next_signal(&self) -> Option<u64> {
        match (self.rsp.next_signal(), self.next_pending()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }
    fn run_to_counted(&mut self, at: u64, bus: &mut Rcp<P>, counts: &mut RspCounts) {
        let mut theirs = n64_rsp::Counts::default();
        self.rsp.run_to_counted(at, bus, &mut theirs);
        self.flush_pending(at, bus);
        let n64_rsp::Counts { cycles, near_stops, far_stops, signal_stops, found } = theirs;
        counts.cycles += cycles;
        counts.near_stops += near_stops;
        counts.far_stops += far_stops;
        counts.signal_stops += signal_stops;
        counts.found += found;
    }
    fn read(&mut self, at: u64, address: u32, bus: &mut Rcp<P>) -> u32 {
        self.flush_pending(at, bus);
        let mut val = self.rsp.read(at, address, bus);
        if (address & 0x000F_FFFF) == 0x0004_0010 {
            if self.pending_sp.is_some() || self.frozen_gfx.is_some() {
                // Report RSP running (HALT=0, BROKE=0) until `pending_sp` delivers completion.
                val &= !3;
            } else if self.hle_broke {
                val |= 2;
            }
        }
        val
    }
    fn write(&mut self, at: u64, address: u32, value: u32, bus: &mut Rcp<P>) {
        self.flush_pending(at, bus);
        if (address & 0x000F_FFFF) == 0x0004_0010 {
            if (value & (1 << 2)) != 0 {
                self.hle_broke = false;
            }
            // If `osSpTaskYield` (`SP_SET_SIG0`) arrives while a long HLE Gfx task is pacing its SP_INTR,
            // finish `pending_sp` promptly so the scheduler can run audio immediately while `pending_dp`
            // preserves RDP frame pacing.
            if (value & (1 << 10)) != 0
                && let Some((sp_at, done_status)) = self.pending_sp
                && sp_at > at + 1_000
            {
                self.pending_sp = Some((at + 1_000, done_status));
            }
        }
        // Intercept `SP_STATUS` (`0x0404_0010`) clear-halt when RSP HLE is active and no SP DMA is in flight.
        if (address & 0x000F_FFFF) == 0x0004_0010
            && (value & 1) != 0
            && (value & 2) == 0
            && (self.rsp.status() & 1) != 0
            && self.pending_sp.is_none()
            && self.frozen_gfx.is_none()
            && !self.rsp.dma.is_busy()
            && self.hle.is_some()
        {
            let mut raw = [0u8; 64];
            for (chunk, addr) in
                raw.as_chunks_mut::<4>().0.iter_mut().zip((0x0400_0FC0..).step_by(4))
            {
                *chunk = self.rsp.read(at, addr, bus).to_be_bytes();
            }
            let task = n64_rsp_hle::OsTask::from_bytes(&raw);
            self.scratch_rdp_words.clear();
            self.scratch_rdp_lens.clear();
            let (outcome, full_sync) = if let Some(hle) = self.hle.as_mut() {
                bus.hle_begin_task();
                let mut hle_bus = RcpHleBus {
                    rcp: bus,
                    full_sync: false,
                    rdp_words: &mut self.scratch_rdp_words,
                    rdp_lens: &mut self.scratch_rdp_lens,
                };
                let out = hle.try_execute(&task, &mut hle_bus);
                (out, hle_bus.full_sync)
            } else {
                (n64_rsp_hle::TaskOutcome::Fallback, false)
            };
            if outcome == n64_rsp_hle::TaskOutcome::Handled {
                // Apply initial SP_STATUS flag clears (keeping RealRsp halted) and schedule SP_INTR + DP_INTR
                // cleanly after `osSpTaskStartGo` returns. Keep `pending_dp` independent of subsequent audio
                // tasks, hold deferred RDP commands until `pending_dp` fires so double-buffered framebuffers
                // are not overwritten while VI scans out the prior frame, and respect `DPC_FREEZE` just like
                // real F3DEX/F3DEX2 FIFO microcode (pausing until the CPU writes `DPC_CLR_FREEZE`).
                let intr_on_break = ((self.rsp.status() & (1 << 6)) != 0
                    || (value & (1 << 8)) != 0)
                    && (value & (1 << 7)) == 0;
                let init_write = (value & !1) | (1 << 1);
                self.rsp.write(at, address, init_write, bus);
                let mut done_status = (1 << 1) | (1 << 14); // SET_HALT | SET_SIG2 (TASKDONE)
                if intr_on_break {
                    done_status |= 1 << 4; // SET_INTR
                }
                let rdp_cmds = self.scratch_rdp_lens.len() as u64;
                let (sp_delay, dp_extra) = if task.task_type == 1 {
                    let sp = (4_000 + rdp_cmds.saturating_mul(100)).min(120_000);
                    let rdp_cycles = bus
                        .devices
                        .dpc
                        .estimate_hle_cycles(&self.scratch_rdp_words, &self.scratch_rdp_lens);
                    let dp = rdp_cycles.saturating_sub(sp).max(2_000);
                    (sp, dp)
                } else {
                    (2_000, 2_000)
                };
                if task.task_type == 1 && (full_sync || !self.scratch_rdp_lens.is_empty()) {
                    if self.pending_dp.is_some() {
                        self.pending_dp = None;
                        self.flush_pending_dp(bus);
                    }
                    if bus.hle_setup_dpc_fifo(task.output_buff) {
                        self.frozen_gfx = Some(FrozenGfx {
                            done_status,
                            sp_delay,
                            dp_extra,
                            full_sync,
                            rdp_words: std::mem::take(&mut self.scratch_rdp_words),
                            rdp_lens: std::mem::take(&mut self.scratch_rdp_lens),
                        });
                        return;
                    }
                }
                self.pending_sp = Some((at + sp_delay, done_status));
                if full_sync {
                    if self.pending_dp.is_some() {
                        self.pending_dp = None;
                        self.flush_pending_dp(bus);
                    }
                    if !self.scratch_rdp_lens.is_empty() {
                        std::mem::swap(&mut self.pending_dp_words, &mut self.scratch_rdp_words);
                        std::mem::swap(&mut self.pending_dp_lens, &mut self.scratch_rdp_lens);
                        self.scratch_rdp_words.clear();
                        self.scratch_rdp_lens.clear();
                    }
                    self.pending_dp_sync = true;
                    self.pending_dp = Some(at + sp_delay + dp_extra);
                } else if !self.scratch_rdp_lens.is_empty() {
                    if self.pending_dp.is_some() {
                        self.pending_dp = None;
                        self.flush_pending_dp(bus);
                    }
                    let mut off = 0usize;
                    for &len in &self.scratch_rdp_lens {
                        let n = usize::from(len);
                        bus.hle_emit_rdp(&self.scratch_rdp_words[off..off + n]);
                        off += n;
                    }
                    self.scratch_rdp_words.clear();
                    self.scratch_rdp_lens.clear();
                }
                return;
            }
            // Flush any deferred HLE RDP commands before handing a fallback graphics task to LLE RSP.
            if task.task_type == 1 && self.pending_dp.is_some() {
                self.pending_dp = None;
                self.flush_pending_dp(bus);
            }
        }
        // Shadow-compare RSP HLE against LLE for the exact same `OSTask` (zero timing drift).
        if (address & 0x000F_FFFF) == 0x0004_0010
            && (value & 1) != 0
            && (value & 2) == 0
            && (self.rsp.status() & 1) != 0
            && !self.rsp.dma.is_busy()
            && self.hle.is_none()
            && self.compare.is_some()
        {
            let mut raw = [0u8; 64];
            for (chunk, addr) in
                raw.as_chunks_mut::<4>().0.iter_mut().zip((0x0400_0FC0..).step_by(4))
            {
                *chunk = self.rsp.read(at, addr, bus).to_be_bytes();
            }
            let mut task = n64_rsp_hle::OsTask::from_bytes(&raw);
            if let Some(cmp) = self.compare.as_mut() {
                cmp.finish_audio(bus);
                if task.task_type == 1 && (task.flags & 1) == 0 {
                    cmp.finish_gfx(bus);
                    if let Some((w, l)) = bus.memory.rdp_tap.as_mut() {
                        w.clear();
                        l.clear();
                    }
                    bus.hle_begin_task();
                    let mut shadow = ShadowHleBus {
                        rcp: bus,
                        rdp_words: Vec::new(),
                        rdp_lens: Vec::new(),
                        writes: Vec::new(),
                    };
                    if let Some(probe) = cmp.probe.as_mut() {
                        let (banner, hash) = n64_rsp_hle::RspHle::signature(&task, &mut shadow);
                        if let Some((area, case)) = probe.next(&banner, hash) {
                            for (offset, bytes) in &case.writes {
                                shadow.rcp.hle_rdram_write(area + offset, bytes);
                            }
                            if !case.writes.is_empty() {
                                task.data_ptr = area;
                                self.rsp.write(at, 0x0400_0FF0, area, shadow.rcp);
                            }
                            cmp.probing = Some(None);
                        }
                    }
                    let (outcome, kind) = cmp.hle.try_execute_with_kind(&task, &mut shadow);
                    if let Some(ours) = cmp.probing.as_mut() {
                        if outcome == n64_rsp_hle::TaskOutcome::Handled {
                            *ours = Some((shadow.rdp_words, shadow.rdp_lens));
                        }
                    } else if outcome == n64_rsp_hle::TaskOutcome::Handled {
                        cmp.active_gfx = Some(PendingGfxShadow {
                            kind,
                            hle_words: shadow.rdp_words,
                            hle_lens: shadow.rdp_lens,
                        });
                    } else {
                        cmp.stats.gfx_fallback_tasks += 1;
                    }
                } else if task.task_type == 2 {
                    bus.hle_begin_task();
                    let mut shadow = ShadowHleBus {
                        rcp: bus,
                        rdp_words: Vec::new(),
                        rdp_lens: Vec::new(),
                        writes: Vec::new(),
                    };
                    let (outcome, _kind) = cmp.hle.try_execute_with_kind(&task, &mut shadow);
                    if outcome == n64_rsp_hle::TaskOutcome::Handled {
                        cmp.active_audio = Some(PendingAudioShadow { writes: shadow.writes });
                    } else {
                        cmp.stats.audio_fallback_tasks += 1;
                    }
                }
            }
        }
        self.rsp.write(at, address, value, bus);
    }
    /// It is read as the processor would, as the console only uses the RSP's functions. Reading DMEM changes nothing.
    fn dmem(&mut self, at: u64, bus: &mut Rcp<P>) -> [u8; 4096] {
        let mut dmem = [0; 4096];
        for (bytes, address) in
            dmem.as_chunks_mut::<4>().0.iter_mut().zip((0x0400_0000..).step_by(4))
        {
            *bytes = self.rsp.read(at, address, bus).to_be_bytes();
        }
        dmem
    }
    fn fits(read: &RealRsp, at: u64) -> bool {
        RealRsp::fits(read, at)
    }
    /// Bit 0 of SP_STATUS (n64brew, Reality Signal Processor/Interface).
    fn halted(&self) -> bool {
        self.pending_sp.is_none()
            && self.pending_dp.is_none()
            && self.frozen_gfx.is_none()
            && (self.rsp.status() & 1 != 0)
    }
    fn dpc_changed(&mut self, at: u64, dpc_frozen: bool) {
        self.rsp.dpc_changed();
        if !dpc_frozen && let Some(fg) = self.frozen_gfx.take() {
            // If the CPU sent `osSpTaskYield` (`SP_SET_SIG0`, readback bit 7) while the task was
            // paused on `DPC_FREEZE`, complete `pending_sp` promptly on thaw (mirroring real
            // F3DEX2 exiting its `DPC_STATUS` spinloop and immediately checking `SIG0`) while
            // keeping `pending_dp` paced for RDP completion.
            let sig0_set = (self.rsp.status() & (1 << 7)) != 0;
            let sp_delay = if sig0_set { fg.sp_delay.min(1_000) } else { fg.sp_delay };
            self.pending_sp = Some((at + sp_delay, fg.done_status));
            if fg.full_sync {
                self.pending_dp_words = fg.rdp_words;
                self.pending_dp_lens = fg.rdp_lens;
                self.pending_dp_sync = true;
                self.pending_dp = Some(at + fg.sp_delay + fg.dp_extra);
            } else if !fg.rdp_lens.is_empty() {
                self.pending_dp_words = fg.rdp_words;
                self.pending_dp_lens = fg.rdp_lens;
                self.pending_dp_sync = false;
                self.pending_dp = Some(at + 1);
            }
        }
    }
    fn drain_hle(&mut self, at: u64, bus: &mut Rcp<P>) {
        if let Some(fg) = self.frozen_gfx.take() {
            bus.hle_clear_dpc_freeze();
            self.hle_broke = true;
            self.rsp.write(at, 0x0404_0010, fg.done_status, bus);
            if !fg.rdp_lens.is_empty() {
                let mut off = 0usize;
                for &len in &fg.rdp_lens {
                    let n = usize::from(len);
                    bus.hle_emit_rdp(&fg.rdp_words[off..off + n]);
                    off += n;
                }
            }
            if fg.full_sync {
                bus.hle_rdp_full_sync();
            }
        }
        if let Some((_, done_status)) = self.pending_sp.take() {
            self.hle_broke = true;
            self.rsp.write(at, 0x0404_0010, done_status, bus);
        }
        if self.pending_dp.take().is_some() {
            self.flush_pending_dp(bus);
        }
    }
}

impl<P: Parts> n64_rsp::Bus for Rcp<P> {
    fn dma_time(&mut self, at: u64, address: u32, bytes: usize, write: bool) -> u32 {
        RspBus::dma_time(self, at, address, bytes, write)
    }
    fn dma_read(&mut self, at: u64, address: u32, data: &mut [u8]) {
        RspBus::dma_read(self, at, address, data);
    }
    fn dma_write(&mut self, at: u64, address: u32, data: &[u8]) {
        RspBus::dma_write(self, at, address, data);
    }
    /// **During a lead,** the RDP's registers as they were at its start ([`crate::rcp::Ahead`]), before their steady times; nothing in the
    /// console changes, and nothing is counted, as a lead can be undone.
    fn read_dpc(&mut self, at: u64, register: u8) -> u32 {
        match &self.ahead {
            Some(ahead) => {
                debug_assert!(at < ahead.steady[usize::from(register & 7)]);
                ahead.values[usize::from(register & 7)]
            }
            None => RspBus::read_dpc(self, at, register),
        }
    }
    fn write_dpc(&mut self, at: u64, register: u8, value: u32, dmem: &[u8; 4096]) {
        RspBus::write_dpc(self, at, register, value, dmem);
    }
    fn set_interrupt(&mut self, at: u64, on: bool) {
        RspBus::set_interrupt(self, at, on);
    }
    /// During a lead, the first of these registers' steady times from its start.
    fn dpc_steady_until(&mut self, at: u64, registers: u8) -> u64 {
        match &self.ahead {
            // It asks for the time of its last read, which can be before the lead and before a change
            Some(ahead)
                if at < ahead.from && self.devices.dpc.changed_after(at, ahead.from, registers) =>
            {
                at + 1
            }
            Some(ahead) => (0..8)
                .filter(|register| registers >> register & 1 != 0)
                .map(|register| ahead.steady[register])
                .min()
                .unwrap_or(u64::MAX)
                .max(at),
            None => RspBus::dpc_steady_until(self, at, registers),
        }
    }
    /// **What a lead may do ahead:** read the RDP's registers before their steady times, and ask how long they stay so.
    fn may_call_ahead(&mut self, call: n64_rsp::CallKind, at: u64) -> bool {
        match (&self.ahead, call) {
            (None, _) => false,
            (Some(ahead), n64_rsp::CallKind::ReadDpc(register)) => {
                at < ahead.steady[usize::from(register & 7)]
            }
            (Some(_), n64_rsp::CallKind::DpcSteady) => true,
        }
    }
}

// The cartridge

/// Makes a [`Counter`] of each field. All fields have to be named, so that a new one cannot be forgotten.
macro_rules! counters {
    ($counts:expr, $t:path { $($f:ident),* $(,)? }) => {{
        let $t { $($f),* } = $counts;
        vec![$(Counter { name: stringify!($f), count: u64::from(*$f) }),*]
    }};
}

impl Cartridge for Cart {
    fn read(&mut self, at: u64, latched: u32, offset: u32, data: &mut [u8]) {
        if latched < 0x0800_0000 {
            // Below the cartridge, the bus has the 64DD or nothing. An even number of bytes was moved before.
            open_bus(latched, data);
        } else {
            Self::read(self, at, latched, offset, data);
        }
    }
    fn write(&mut self, at: u64, latched: u32, offset: u32, data: &[u8]) {
        if latched >= 0x0800_0000 {
            Self::write(self, at, latched, offset, data);
        }
    }
    fn battery(&self) -> Vec<u8> {
        Self::battery(self)
    }
    fn battery_changes(&self) -> u64 {
        Self::battery_changes(self)
    }
    fn counters(&self) -> Vec<Counter> {
        counters!(
            self.counts(),
            n64_cart::Counts {
                unknown_reads,
                quiet_reads,
                nothing_reads,
                nothing_writes,
                found_sram,
                found_sram_by_zero,
                found_flash,
                sram_became_flash,
                outside_reads,
                outside_writes,
                outside_lowest,
                outside_highest,
                rom_reads_past_end,
                rom_writes,
                flash_unknown,
                flash_ignored,
                flash_reads_while_busy,
                flash_not_erased,
            }
        )
    }
}

// The PIF

/// The bits of `n64-pif`'s buttons, in the order of [`BUTTONS`].
const PAD: [u16; BUTTONS.len()] = {
    use n64_pif::Pad;
    [
        Pad::A,
        Pad::B,
        Pad::Z,
        Pad::START,
        Pad::UP,
        Pad::DOWN,
        Pad::LEFT,
        Pad::RIGHT,
        Pad::L,
        Pad::R,
        Pad::C_UP,
        Pad::C_DOWN,
        Pad::C_LEFT,
        Pad::C_RIGHT,
    ]
};

/// What is held, as `n64-pif` asks for it.
struct Held<'a>(&'a [Pad; 4]);

impl Outside for Held<'_> {
    fn pad(&mut self, port: usize) -> n64_pif::Pad {
        let Pad { buttons, x, y } = self.0.get(port).copied().unwrap_or_default();
        let bits = PAD.iter().enumerate().filter(|&(bit, _)| buttons >> bit & 1 != 0);
        n64_pif::Pad { buttons: bits.fold(0, |all, (_, &bit)| all | bit), x, y }
    }
}

fn data(pak: &n64_pif::Pak) -> Option<&MemoryPak> {
    match pak {
        n64_pif::Pak::Memory(pak) => Some(pak),
        n64_pif::Pak::None | n64_pif::Pak::Rumble(_) => None,
    }
}

impl Pif for n64_pif::Pif {
    fn read_word(&mut self, at: u64, address: u32) -> u32 {
        Self::read_word(self, at, address)
    }
    fn write_word(&mut self, at: u64, address: u32, value: u32) {
        Self::write_word(self, at, address, value);
    }
    fn write_block(&mut self, at: u64, address: u32, data: &[u8; 64]) {
        Self::write_block(self, at, address, data);
    }
    fn read_block(&mut self, at: u64, address: u32, pads: &[Pad; 4]) -> ([u8; 64], u64) {
        let block = Self::read_block(self, at, address, &mut Held(pads));
        (block.data, block.wait)
    }
    fn reset_button(&mut self, at: u64, pressed: bool) {
        Self::reset_button(self, at, pressed);
    }
    fn next_event(&self) -> u64 {
        Self::next_event(self)
    }
    fn event(&mut self, at: u64) -> Option<PifEvent> {
        Some(match Self::event(self, at)? {
            n64_pif::Event::ResetWarning => PifEvent::ResetWarning,
            n64_pif::Event::Nmi => PifEvent::Nmi,
            n64_pif::Event::Freeze => PifEvent::Freeze,
        })
    }
    fn warns_of_reset(&self) -> bool {
        Self::warns_of_reset(self)
    }
    fn plug(&mut self, port: usize, plugged: bool) {
        Self::plug(self, port, plugged);
    }
    fn insert(&mut self, port: usize, pak: Pak) -> Result<Option<Vec<u8>>, String> {
        let pak = match pak {
            Pak::None => n64_pif::Pak::None,
            Pak::Memory(data) => n64_pif::Pak::Memory(MemoryPak::new(&data)?),
            Pak::Rumble => n64_pif::Pak::Rumble(n64_pif::RumblePak::default()),
        };
        let before = Self::insert(self, port, pak);
        Ok(data(&before).map(|pak| pak.data().to_vec()))
    }
    fn pak(&self, port: usize) -> Option<&[u8]> {
        Some(data(Self::pak(self, port)?)?.data())
    }
    fn pak_changes(&self, port: usize) -> u64 {
        Self::pak(self, port).and_then(data).map_or(0, MemoryPak::changes)
    }
    fn rumbles(&self, port: usize) -> bool {
        Self::rumbles(self, port)
    }
    fn battery(&self, at: u64) -> Vec<u8> {
        Self::battery(self, at)
    }
    fn battery_changes(&self) -> u64 {
        Self::battery_changes(self)
    }
    fn counters(&self) -> Vec<Counter> {
        counters!(
            self.counts(),
            n64_pif::Counts {
                eeprom_asked_unknown,
                eeprom_grew,
                eeprom_read_while_busy,
                eeprom_write_while_busy,
                clock_commands,
                bad_addresses,
                paks_before_info,
                joybus_resets,
                joybus_flags,
                frames_changed,
                commands_before_boot_ended,
                reads_before_boot_ended,
                challenges_6105,
                other_challenges,
                resets_too_early,
            }
        )
    }
}

/// The RSP at power-on. Its recompiler is put in by [`crate::Console::use_rsp_recompiler`], which [`crate::Console::new`] calls unless
/// [`crate::Options::rsp_recompiler`] is off.
fn new_rsp() -> KeptRsp {
    KeptRsp::new(RealRsp::new())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_button_is_the_one_that_it_is_called() {
        let held = |buttons| Held(&[Pad { buttons, x: 1, y: -2 }; 4]).pad(3).buttons;
        let bit = |id| 1 << BUTTONS.iter().position(|button| button.id == id).unwrap();
        use n64_pif::Pad as P;
        for (id, button) in [
            ("a", P::A),
            ("b", P::B),
            ("z", P::Z),
            ("start", P::START),
            ("up", P::UP),
            ("down", P::DOWN),
            ("left", P::LEFT),
            ("right", P::RIGHT),
            ("l", P::L),
            ("r", P::R),
            ("c_up", P::C_UP),
            ("c_down", P::C_DOWN),
            ("c_left", P::C_LEFT),
            ("c_right", P::C_RIGHT),
        ] {
            assert_eq!(held(bit(id)), button, "{id}");
        }
        assert_eq!(held(u16::MAX), PAD.iter().fold(0, |all, bit| all | bit));
    }

    #[test]
    fn each_value_of_a_setting_is_the_choice_that_it_is_called() {
        let values = |at: usize| crate::SETTINGS[at].values.iter().map(|value| value.0);
        for (value, id) in values(SAVE).enumerate() {
            let expected = match id {
                "auto" => None,
                "none" => Some(SaveKind::Nothing),
                "eeprom4k" => Some(SaveKind::Eeprom4k),
                "eeprom16k" => Some(SaveKind::Eeprom16k),
                "sram" => Some(SaveKind::Sram),
                _ => Some(SaveKind::Flash),
            };
            assert_eq!(save_kind(value), expected, "{id}");
        }
        for (value, id) in values(CIC).enumerate() {
            let name = cic(value).map_or("auto", |cic| cic.name(boot::Region::Ntsc));
            assert_eq!(name, id);
        }
    }
}
