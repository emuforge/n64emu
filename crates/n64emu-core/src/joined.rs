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
    real_rdp::{self, RealRdp},
    settings::{CIC, OWN_START, SAVE},
    trial,
};

/// A console made of the real parts, with this RDP.
pub(crate) struct Real<D>(PhantomData<D>);

impl<D: Rdp> Parts for Real<D> {
    type Processor = Cpu;
    type Rsp = RealRsp;
    type Rdp = D;
    type Cartridge = Cart;
    type Pif = n64_pif::Pif;
}

/// The one that a front end gets.
#[cfg(not(test))]
pub(crate) type Joined = Real<RealRdp>;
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
    let mut rsp = Box::new([0; 0x2000]);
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
    let mut rsp = Box::new([0; 0x2000]);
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
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Cpu {
    pub(crate) processor: Vr4300,
    frozen: bool,
    /// **For developers:** the exceptions that it took, while this is there. It is in no state.
    pub(crate) watch: Option<Vec<Exception>>,
    /// **For developers:** each change of Status while exceptions are watched: the cycle, the address of the instruction and the new value.
    pub(crate) statuses: Vec<(u64, u64, u64)>,
    /// **For developers:** it stops as soon as its next instruction is at one of these physical addresses, through KSEG0 or KSEG1, and
    /// notes it in `arrived`. It is in no state.
    pub(crate) stop_at: Vec<u32>,
    pub(crate) arrived: bool,
    /// The recompiler, if it is on. It is in no state.
    pub(crate) recompiler: Recompiling,
}

/// The processor's recompiler, if it is on. **It is no state:** a copy has a new one without units, and all are equal.
#[derive(Default)]
pub(crate) struct Recompiling {
    mode: crate::console::Recompiler,
    /// One for every type of bus: the console's, and the one that holds the pins while the processor waits.
    jit: Option<Box<n64_vr4300_jit::Jit>>,
    /// The processor's list of hot code from an earlier run, which it compiles when it is made.
    hot: Option<n64_jit::HotList>,
}

impl Recompiling {
    /// Turns it on or off.
    pub(crate) fn set(&mut self, mode: crate::console::Recompiler) {
        self.mode = mode;
        self.jit = None;
    }

    /// The processor's list of hot code from an earlier run ([`Console::use_hot_code`](crate::Console::use_hot_code)): compiled now if
    /// the recompiler is made, or when it is.
    pub(crate) fn use_hot(&mut self, hot: n64_jit::HotList) {
        if let Some(jit) = self.jit.as_mut() {
            jit.prepare(&hot);
        }
        self.hot = Some(hot);
    }

    /// The processor's list of hot code: the recompiler's if it is on and was made, otherwise the one it was given.
    pub(crate) fn hot_list(&self) -> Option<n64_jit::HotList> {
        self.jit.as_ref().and_then(|jit| jit.hot_list()).or_else(|| self.hot.clone())
    }

    /// **For developers:** what it did.
    pub(crate) fn counts(&self) -> Option<n64_vr4300_jit::Counts> {
        self.jit.as_ref().map(|jit| jit.counts())
    }

    /// Runs the processor, with it if it is on, on a bus of any type.
    fn run<B: n64_vr4300::Bus>(&mut self, processor: &mut Vr4300, bus: &mut B, until: u64) {
        use crate::console::Recompiler;
        use n64_vr4300_jit::Jit;
        if self.mode == Recompiler::Off {
            processor.run(bus, until);
            return;
        }
        if self.jit.is_none() {
            let check = if self.mode == Recompiler::Lockstep {
                n64_jit::Check::Lockstep
            } else {
                n64_jit::Check::Off
            };
            match Jit::new(check) {
                Ok(mut jit) => {
                    // The hot code of an earlier run, before the first instruction.
                    if let Some(hot) = &self.hot {
                        jit.prepare(hot);
                    }
                    self.jit = Some(Box::new(jit));
                }
                // Without a recompiler for this host, the interpreter runs.
                Err(_) => self.mode = Recompiler::Off,
            }
        }
        match self.jit.as_mut() {
            Some(jit) => jit.run(processor, bus, until),
            None => processor.run(bus, until),
        }
    }
}

impl Clone for Recompiling {
    fn clone(&self) -> Self {
        Self { mode: self.mode, jit: None, hot: self.hot.clone() }
    }
}

impl PartialEq for Recompiling {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl std::fmt::Debug for Recompiling {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Recompiling").field("mode", &self.mode).finish_non_exhaustive()
    }
}

impl Default for Cpu {
    fn default() -> Self {
        Self {
            processor: Vr4300::new(),
            frozen: false,
            watch: None,
            statuses: Vec::new(),
            stop_at: Vec::new(),
            arrived: false,
            recompiler: Recompiling::default(),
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

impl Stateful for Cpu {
    fn state(&mut self, io: &mut StateIo) {
        self.processor.state(io);
        io.section(*b"HALT", 1, |io, _| self.frozen.state(io));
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
        self.processor.set_pc(start.pc);
        self.processor.wait_until(self.processor.now() + start.wait);
    }

    fn run(&mut self, bus: &mut Bus<P>) {
        if self.frozen {
            return;
        }
        if self.watch.is_some() || !self.stop_at.is_empty() {
            self.run_watched(bus);
        } else {
            self.recompiler.run(&mut self.processor, bus, u64::MAX);
        }
    }

    fn freeze(&mut self) {
        self.frozen = true;
    }
    /// The bus gives 5 pins, as Cause has them.
    fn sees_pins(&self, pins: u8) -> bool {
        self.processor.pins() == pins & 0x1F
    }

    fn waits_until(&self) -> Option<u64> {
        if self.frozen || self.watch.is_some() {
            return None;
        }
        self.processor.waits_until()
    }

    fn run_held(&mut self, bus: &mut Bus<P>, pins: u8, stop: u64) {
        debug_assert!(
            stop <= bus.stop_at()
                && Processor::<P>::waits_until(self).is_some_and(|until| stop < until)
        );
        // While it waits, with the pins as they were: the recompiler too, as its units serve every type of bus
        self.recompiler.run(&mut self.processor, &mut Waiting { bus, pins, stop }, u64::MAX);
    }

    fn now(&self) -> u64 {
        self.processor.now()
    }

    /// It is never before the stop, unless it is frozen. How far past it it can be depends on its last access, which can
    /// wait for the PIF.
    fn fits(read: &Self, at: u64) -> bool {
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
    fn pass_stop(&mut self, waiting: bool) -> bool {
        Self::pass_stop(self, waiting)
    }
}

/// **The bus as it was,** for a processor that waits and catches up: its pins and its stop are those of an earlier time. It is only used
/// where the processor makes no access, as it goes around a loop that waits ([`Processor::run_held`]). An access would come too late, so
/// debug builds panic.
struct Waiting<'a, P: Parts> {
    bus: &'a mut Bus<P>,
    pins: u8,
    stop: u64,
}

impl<P: Parts> n64_vr4300::Bus for Waiting<'_, P> {
    fn read(&mut self, at: u64, address: u32, size: n64_vr4300::Size) -> (u64, u32) {
        debug_assert!(false, "an access while the processor waits");
        n64_vr4300::Bus::read(self.bus, at, address, size)
    }
    fn write(&mut self, at: u64, address: u32, size: n64_vr4300::Size, value: u64) -> u32 {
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
        self.pins
    }
}

// The RSP

impl<P: Parts> Rsp<P> for RealRsp {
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
    fn run_to(&mut self, at: u64, bus: &mut Rcp<P>) {
        Self::run_to(self, at, bus);
    }
    fn clock(&self) -> u64 {
        self.clock
    }
    fn far_event(&mut self) -> Option<u64> {
        Self::far_event(self)
    }
    fn run_to_signal(&mut self, at: u64, bus: &mut Rcp<P>) -> u64 {
        Self::run_to_signal(self, at, bus)
    }
    fn run_to_call(&mut self, at: u64, bus: &mut Rcp<P>) -> u64 {
        Self::run_to_call(self, at, bus)
    }
    fn mark(&mut self) -> bool {
        Self::mark(self);
        true
    }
    fn rewind(&mut self) -> bool {
        Self::rewind(self)
    }
    fn next_event(&self) -> Option<u64> {
        Self::next_event(self)
    }
    fn next_signal(&self) -> Option<u64> {
        Self::next_signal(self)
    }
    fn run_to_counted(&mut self, at: u64, bus: &mut Rcp<P>, counts: &mut RspCounts) {
        let mut theirs = n64_rsp::Counts::default();
        Self::run_to_counted(self, at, bus, &mut theirs);
        let n64_rsp::Counts { cycles, near_stops, far_stops, signal_stops, found } = theirs;
        counts.cycles += cycles;
        counts.near_stops += near_stops;
        counts.far_stops += far_stops;
        counts.signal_stops += signal_stops;
        counts.found += found;
    }
    fn read(&mut self, at: u64, address: u32, bus: &mut Rcp<P>) -> u32 {
        Self::read(self, at, address, bus)
    }
    fn write(&mut self, at: u64, address: u32, value: u32, bus: &mut Rcp<P>) {
        Self::write(self, at, address, value, bus);
    }
    /// It is read as the processor would, as the console only uses the RSP's functions. Reading DMEM changes nothing.
    fn dmem(&mut self, at: u64, bus: &mut Rcp<P>) -> [u8; 4096] {
        let mut dmem = [0; 4096];
        for (bytes, address) in
            dmem.as_chunks_mut::<4>().0.iter_mut().zip((0x0400_0000..).step_by(4))
        {
            *bytes = Self::read(self, at, address, bus).to_be_bytes();
        }
        dmem
    }
    fn fits(read: &Self, at: u64) -> bool {
        Self::fits(read, at)
    }
    /// Bit 0 of SP_STATUS (n64brew, Reality Signal Processor/Interface).
    fn halted(&self) -> bool {
        self.status() & 1 != 0
    }
    fn dpc_changed(&mut self) {
        Self::dpc_changed(self);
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
                unanswered_challenges,
                other_challenges,
                resets_too_early,
            }
        )
    }
}

/// The RSP at power-on. Its recompiler is put in by [`crate::Console::use_rsp_recompiler`] (feature `rsp-jit`), and is off by default.
fn new_rsp() -> RealRsp {
    RealRsp::new()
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
