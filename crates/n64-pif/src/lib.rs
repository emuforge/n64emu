//! The PIF: its RAM, the joybus with controllers and their paks, the cartridge's EEPROM and clock, the security
//! chip (CIC), and the state in which a game's own boot code begins. **There is no program of the PIF's or the
//! CIC's here:** what they do from outside is our own code, and the rest is not known.
//! `docs/hw/controllers-and-pif.md` says what each rule rests on, and what is a guess or missing.
//!
//! It knows no console and no SI timing. The player's time is given to it, and it never asks the computer's clock.
//!
//! **Time** is in the RCP's cycles since power-on (62.5 MHz, 16 ns each). A reset does not set it back.
//!
//! **What the console does with it:**
//! 1. [`boot::choose`] finds the cartridge's security chip, on consoles of its own. [`boot::begin`] gives the state
//!    in which the game's boot code begins.
//! 2. [`Pif::load_battery`] with what was kept, and [`Pif::insert`] for each pak. Then [`Pif::power_on`].
//! 3. The four kinds of access that the SI has. [`Pif::read_block`] also says how long the PIF takes before it answers.
//! 4. [`Pif::next_event`] is one of the times at which the processor has to stop. Then [`Pif::event`], until it gives
//!    nothing. Each access and each call about the reset button can change that time.
//! 5. [`Pif::battery`] and the paks' data when their counters are other numbers than before, and at the end.
#![forbid(unsafe_code)]

pub mod boot;
mod clock;
mod controller;
mod eeprom;
mod joybus;

use forge_state::{StateIo, Stateful};

use clock::Clock;
pub use clock::{ClockSetup, LocalTime};
use controller::Port;
pub use controller::{MemoryPak, Pad, Pak, RumblePak, address_checksum, data_checksum};
pub use eeprom::{Eeprom, EepromFound};
use joybus::{CHANNELS, NOTHING, Reply};

/// Cycles in a second.
pub const HZ: u64 = 62_500_000;
/// How long a game has to end the boot with command 08h, counted from power-on or the NMI: about 5 seconds (n64brew, PIF-NUS).
const BOOT_CYCLES: u64 = 5 * HZ;
/// How long a game has between the warning and the NMI: 500 ms (the same page).
const WARNING_CYCLES: u64 = HZ / 2;
/// How many bytes of RAM there are, and where they are in its address space of 2 KB.
const RAM: usize = 64;
const RAM_AT: usize = 0x7C0;

/// What comes from outside while the console runs.
pub trait Outside {
    /// The controller in port 0 to 3.
    ///
    /// **It is called once for each time that a game reads a controller with command 01h, in the order of the console's accesses,
    /// and never for anything else:** not for a state, a picture, or frames that nobody sees. The one who implements it holds what it
    /// answers. Within one read, port 3 comes first and port 0 last, as the PIF runs them.
    ///
    /// **A movie that has input for each of these calls has to save its place in itself with a state.** That place is
    /// outside of this crate.
    fn pad(&mut self, port: usize) -> Pad;
}

impl Outside for [Pad; 4] {
    fn pad(&mut self, port: usize) -> Pad {
        self.get(port).copied().unwrap_or_default()
    }
}

/// No pads: for a trial ([`boot::choose`]). Nobody is asked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NoPads;

impl Outside for NoPads {
    fn pad(&mut self, _port: usize) -> Pad {
        Pad::default()
    }
}

/// How often a game did something whose result is ambiguous or a guess, since power-on. **It is for finding out how
/// often that happens, from outside.** It is in no state and in no battery data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Games asked what is on the cartridge's channel before it was known if there is an EEPROM. They were told 4K.
    pub eeprom_asked_unknown: u64,
    /// The EEPROM became one of 16K, as a game used a block above 63.
    pub eeprom_grew: u64,
    /// Reads of an EEPROM that was busy with a write.
    pub eeprom_read_while_busy: u64,
    /// Writes then, which the EEPROM refused, as documented.
    pub eeprom_write_while_busy: u64,
    /// Commands that the clock answered.
    pub clock_commands: u64,
    /// Commands for a pak with a bad address checksum.
    pub bad_addresses: u64,
    /// Commands for a new pak before a game asked what is there. They do not reach it, as documented.
    pub paks_before_info: u64,
    /// Reset signals on the joybus. What devices do then is not known.
    pub joybus_resets: u64,
    /// Exchanges with bit 2 of the command byte, which changes the waiting time and, with bit 3, the stop bit.
    pub joybus_flags: u64,
    /// Exchanges that no longer fitted, as the game changed the frame after it was taken apart.
    pub frames_changed: u64,
    /// Writes before the game ended the boot that had the bit for a frame or a challenge. They are not looked at
    /// until then, **which is a guess. A game that uses the joybus that early would show that it is wrong.**
    pub commands_before_boot_ended: u64,
    /// Reads of 64 bytes then, which do not run the joybus. It is the same guess, and shows the same.
    pub reads_before_boot_ended: u64,
    /// Challenges to a 6105 or 7105, which `n64-cic-6105` answers.
    pub challenges_6105: u64,
    /// Challenges to another chip, which gives back all bits turned around.
    pub other_challenges: u64,
    /// Presses of the reset button that did nothing, as the game had not ended the boot yet.
    pub resets_too_early: u64,
}

/// What has to be given when the console is turned on. **All of it is input:** a movie or a test fixes it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PowerOn {
    /// The cartridge's security chip, from [`boot::choose`].
    pub cic: boot::Cic,
    /// The EEPROM, from `n64-cart`'s `setup`.
    pub eeprom: Eeprom,
    /// The clock. A homebrew game's header can say that it has one.
    pub clock: ClockSetup,
    /// The player's date and time. **The cartridge's clock keeps how far it is ahead of it, and whether it is
    /// stopped.** So it goes on while the console is off, and goes back when the player's time does: it is right
    /// again when the player's time is. When this is `None`, the player's time goes on from where it was when
    /// [`Pif::battery`] was last taken, or from 2000-01-01. Nothing is lost either way, and no value is refused.
    ///
    /// While the console is on, the clock goes on with the console's own time only. **A loaded state goes on from
    /// its own clock,** until the console is turned on again.
    pub time: Option<LocalTime>,
    /// The PIF's RAM, from [`boot::Begin::pif_ram`].
    pub ram: [u8; RAM],
}

impl Default for PowerOn {
    fn default() -> Self {
        Self {
            cic: boot::Cic::default(),
            eeprom: Eeprom::default(),
            clock: ClockSetup::default(),
            time: None,
            ram: [0; RAM],
        }
    }
}

/// What a read of 64 bytes gave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub struct Block {
    /// The 64 bytes, as the PIF sends them **after** it waited.
    pub data: [u8; RAM],
    /// How many cycles the PIF takes on the joybus before it answers. The SI's own time comes on top.
    /// **The buttons are asked for when the read begins** (a guess): the console asks them a little later.
    pub wait: u64,
}

/// What the PIF does to the processor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The reset button was pressed: [`Pif::warns_of_reset`] is on now.
    ResetWarning,
    /// The processor gets an NMI, and the boot begins again ([`boot::begin`] with a reset). The warning is off again (a
    /// guess).
    Nmi,
    /// The game did not end the boot in time. The processor stops, and only power-on helps.
    Freeze,
}

/// The PIF, and all that is on its joybus.
///
/// Two are equal when their [`Counts`] and the counters for what is kept are too. To compare what a game can see, compare their
/// saved states.
#[derive(Clone, Debug, PartialEq)]
pub struct Pif {
    ram: [u8; RAM],
    channels: [u8; CHANNELS],
    cic: boot::Cic,
    /// The game did not end the boot yet.
    booting: bool,
    frozen: bool,
    /// The reset button is held.
    pressed: bool,
    warning: bool,
    /// The NMI waits only for the button to be let go.
    waits_for_button: bool,
    /// Times at which something happens, or `u64::MAX`.
    warning_at: u64,
    grace_ends: u64,
    nmi_at: u64,
    boot_ends: u64,
    ports: [Port; 4],
    eeprom: eeprom::Chip,
    clock: Clock,
    changes: u64,
    counts: Counts,
}

impl Pif {
    /// A console that is off, with nothing plugged in.
    #[must_use]
    pub fn new() -> Self {
        let mut pif = Self {
            ram: [0; RAM],
            channels: [NOTHING; CHANNELS],
            cic: boot::Cic::default(),
            booting: true,
            frozen: false,
            pressed: false,
            warning: false,
            waits_for_button: false,
            warning_at: u64::MAX,
            grace_ends: u64::MAX,
            nmi_at: u64::MAX,
            boot_ends: u64::MAX,
            ports: std::array::from_fn(|_| Port::default()),
            eeprom: eeprom::Chip::new(),
            clock: Clock::default(),
            changes: 0,
            counts: Counts::default(),
        };
        pif.power_on(PowerOn::default());
        pif
    }

    /// The PIF for one candidate of [`boot::choose`], turned on. **Nothing of the player's is in it:** no controllers, an empty
    /// EEPROM that is not known yet, and always the same time. Use it with [`NoPads`].
    #[must_use]
    pub fn for_trial(cic: boot::Cic, begin: &boot::Begin) -> Self {
        let mut pif = Self::new();
        pif.power_on(PowerOn { cic, ram: begin.pif_ram, ..PowerOn::default() });
        pif
    }

    /// Turns it on at time 0, just as the game's boot code begins: the PIF's ROM is locked, the boot code was checked, and the
    /// 5 seconds to end the boot begin. (They began a little earlier on the console, with the PIF's own boot program. How long
    /// that takes is not known.) What is plugged in, and what is kept, stays.
    pub fn power_on(&mut self, start: PowerOn) {
        let PowerOn { cic, eeprom, clock, time, ram } = start;
        self.ram = ram;
        self.channels = [NOTHING; CHANNELS];
        self.cic = cic;
        self.booting = true;
        self.frozen = false;
        self.pressed = false;
        self.warning = false;
        self.waits_for_button = false;
        self.warning_at = u64::MAX;
        self.grace_ends = u64::MAX;
        self.nmi_at = u64::MAX;
        self.boot_ends = BOOT_CYCLES;
        self.ports.iter_mut().for_each(Port::power_on);
        self.eeprom.power_on(eeprom);
        self.clock.power_on(clock, time);
        self.counts = Counts::default();
    }

    /// The SI reads a word. Of the address, bits 2 to 10 count. The PIF's ROM is locked, so it reads as 0. Reading this way
    /// never runs the joybus. Nothing depends on the time yet.
    #[must_use]
    pub fn read_word(&self, _at: u64, address: u32) -> u32 {
        u32::from_be_bytes(self.bytes(address))
    }

    /// The SI writes a word. A write to the ROM does nothing. **Commands in the last byte are done at once:** how long they take is not
    /// known. Before the game ended the boot, only 08h does something (a guess, as for [`Pif::read_block`]).
    pub fn write_word(&mut self, at: u64, address: u32, value: u32) {
        self.store(at, address, &value.to_be_bytes());
    }

    /// The SI writes 64 bytes, in the same way. An address other than that of the RAM goes on into it, and
    /// around the 2 KB (a guess).
    pub fn write_block(&mut self, at: u64, address: u32, data: &[u8; RAM]) {
        self.store(at, address, data);
    }

    /// The SI reads 64 bytes. **The joybus runs first, with each call.** So the console calls it once for each read, when
    /// the read begins. Before the game ended the boot (08h), it does not run, and frames are not taken apart. **That is a
    /// guess.** A game that uses the joybus before that would get no answers ([`Counts::reads_before_boot_ended`]).
    pub fn read_block(&mut self, at: u64, address: u32, outside: &mut impl Outside) -> Block {
        let wait = if self.booting {
            self.counts.reads_before_boot_ended += 1;
            0
        } else {
            joybus::run(self, at, outside)
        };
        Block { data: self.bytes(address), wait }
    }

    /// Bytes from this address on.
    fn bytes<const N: usize>(&self, address: u32) -> [u8; N] {
        std::array::from_fn(|n| {
            let at = ((address as usize & 0x7FC) + n) & 0x7FF;
            at.checked_sub(RAM_AT).map_or(0, |at| self.ram[at])
        })
    }

    fn store(&mut self, at: u64, address: u32, data: &[u8]) {
        for (&byte, n) in data.iter().zip(0_usize..) {
            let to = ((address as usize & 0x7FC) + n) & 0x7FF;
            if let Some(to) = to.checked_sub(RAM_AT) {
                self.ram[to] = byte;
            }
        }
        self.run_commands(at);
    }

    /// Does what the command byte says, and takes its bits away. The PIF looks at it all the time, so it does not matter which
    /// write set them.
    ///
    /// **It is a guess that frames and challenges are not looked at before the game ended the boot with 08h.** n64brew's PIF-NUS
    /// page has one table of commands for the time of the boot, without them, and another for the time after it. If this is
    /// wrong, a game that asks for its controllers or its EEPROM that early finds its own frame unchanged
    /// here, with the bit still set, and no answers. It could wait for the bit, or think that nothing is plugged in.
    fn run_commands(&mut self, _at: u64) {
        let command = self.ram[RAM - 1];
        if self.booting {
            // 10h, 20h and 40h were done before the boot code began, and do nothing here (a guess).
            if command & 8 == 0 {
                self.counts.commands_before_boot_ended += u64::from(command & 3 != 0);
                return;
            }
            self.booting = false;
            self.boot_ends = u64::MAX;
            self.ram[RAM - 1] &= !8;
        }
        if command & 2 != 0 {
            self.challenge();
        }
        if command & 1 != 0 {
            self.channels = joybus::parse(&self.ram);
        }
        self.ram[RAM - 1] &= !3;
    }

    /// The 15 bytes from 30h on go to the security chip, and its answer comes back in their place (n64brew, PIF-NUS and
    /// CIC-NUS). A 6105 or 7105 answers with its own calculation, which is `n64-cic-6105`'s, ported from X-Scale's
    /// algorithm. All others give back each bit turned around. **That the answer is there at once is a guess.**
    fn challenge(&mut self) {
        let question: &mut [u8; n64_cic_6105::LEN] =
            (&mut self.ram[0x30..0x3F]).try_into().expect("30h to 3Eh are 15 bytes");
        if self.cic == boot::Cic::C6105 {
            self.counts.challenges_6105 += 1;
            *question = n64_cic_6105::answer(question);
        } else {
            self.counts.other_challenges += 1;
            question.iter_mut().for_each(|byte| *byte = !*byte);
        }
    }

    /// The game ended the boot: command 08h was written. **A trial has passed then** ([`boot::Trial::Passed`]).
    #[must_use]
    pub const fn boot_ended(&self) -> bool {
        !self.booting
    }

    /// The reset button is pressed or let go. It does nothing before the game ended the boot (n64brew, PIF-NUS), or while a
    /// reset is under way. One that is still held when the boot ends does nothing either (a guess).
    pub fn reset_button(&mut self, at: u64, pressed: bool) {
        let before = std::mem::replace(&mut self.pressed, pressed);
        if pressed && !before {
            if self.booting {
                self.counts.resets_too_early += 1;
            } else if !self.warning && self.warning_at == u64::MAX {
                self.warning_at = at;
            }
        }
        if !pressed && self.waits_for_button {
            self.waits_for_button = false;
            self.nmi_at = at;
        }
    }

    /// When [`Pif::event`] could next have something, or `u64::MAX`. **It can be too early, and never too late.**
    #[must_use]
    pub const fn next_event(&self) -> u64 {
        if self.frozen {
            return u64::MAX;
        }
        let times = [self.warning_at, self.grace_ends, self.nmi_at, self.boot_ends];
        let mut first = times[0];
        let mut n = 1;
        while n < times.len() {
            if times[n] < first {
                first = times[n];
            }
            n += 1;
        }
        first
    }

    /// What happens at or before this time, one at a time and in order. The console asks until there is nothing.
    #[must_use]
    pub fn event(&mut self, at: u64) -> Option<Event> {
        loop {
            let next = self.next_event();
            if next > at || next == u64::MAX {
                return None;
            }
            if self.nmi_at == next {
                self.nmi_at = u64::MAX;
                self.warning = false;
                self.booting = true;
                self.boot_ends = next.saturating_add(BOOT_CYCLES);
                return Some(Event::Nmi);
            }
            if self.warning_at == next {
                self.warning_at = u64::MAX;
                self.warning = true;
                self.grace_ends = next.saturating_add(WARNING_CYCLES);
                return Some(Event::ResetWarning);
            }
            if self.grace_ends == next {
                // The NMI comes when the button is let go, however long that takes.
                self.grace_ends = u64::MAX;
                if self.pressed {
                    self.waits_for_button = true;
                } else {
                    self.nmi_at = next;
                }
                continue;
            }
            self.boot_ends = u64::MAX;
            self.frozen = true;
            return Some(Event::Freeze);
        }
    }

    /// The interrupt pin that warns of a reset (Int2).
    #[must_use]
    pub const fn warns_of_reset(&self) -> bool {
        self.warning
    }

    /// The PIF stopped the processor, until the console is turned on again.
    #[must_use]
    pub const fn frozen(&self) -> bool {
        self.frozen
    }

    /// Plugs a controller into port 0 to 3, or takes it out. Its pak stays with the port. Any other port is ignored.
    pub fn plug(&mut self, port: usize, plugged: bool) {
        if let Some(port) = self.ports.get_mut(port)
            && port.plugged != plugged
        {
            port.plugged = plugged;
            port.power_on();
        }
    }

    /// Whether there is a controller in this port.
    #[must_use]
    pub fn plugged(&self, port: usize) -> bool {
        self.ports.get(port).is_some_and(|p| p.plugged)
    }

    /// Puts a pak into a port's controller, and gives back the one that was there, so that its data can be kept. Without
    /// such a port, it gives back the same one.
    #[must_use = "the pak that was there can have data to keep"]
    pub fn insert(&mut self, port: usize, pak: Pak) -> Pak {
        match self.ports.get_mut(port) {
            Some(port) => port.insert(pak),
            None => pak,
        }
    }

    /// The pak in a port's controller. [`MemoryPak::data`] is what its battery keeps. **It is the player's and not the
    /// cartridge's, so it is kept apart from [`Pif::battery`].**
    #[must_use]
    pub fn pak(&self, port: usize) -> Option<&Pak> {
        self.ports.get(port).map(|p| &p.pak)
    }

    /// The motor of the port's Rumble Pak runs.
    #[must_use]
    pub fn rumbles(&self, port: usize) -> bool {
        self.ports.get(port).is_some_and(Port::rumbles)
    }

    /// What was found out about the EEPROM, for `n64-cart`'s `setup`. [`Pif::battery`] keeps it.
    #[must_use]
    pub const fn eeprom_found(&self) -> EepromFound {
        self.eeprom.found
    }

    /// How often something ambiguous or a guess happened since power-on.
    #[must_use]
    pub const fn counts(&self) -> &Counts {
        &self.counts
    }

    /// **What the cartridge keeps when the console is off:** the EEPROM with what was found out about it, all 2 KB
    /// if a game ever used it, and the clock with its offset. Paks are kept apart ([`Pif::pak`]).
    #[must_use]
    pub fn battery(&self, at: u64) -> Vec<u8> {
        let used = self.eeprom.found.used;
        let mut kept = KeptData {
            found: self.eeprom.found,
            eeprom: if used { self.eeprom.memory.to_vec() } else { Vec::new() },
            clock: self.clock.keep(at),
        };
        let mut io = StateIo::save();
        kept.section(&mut io);
        io.into_bytes()
    }

    /// Takes what [`Pif::battery`] gave, also from older builds, **before [`Pif::power_on`]** (and before `n64-cart`'s
    /// `setup`). An EEPROM that is shorter is filled up as an empty one is (FFh).
    ///
    /// # Errors
    /// It is damaged, from a newer build, or has more than the EEPROM holds. **Then nothing changed. Keep that
    /// file, and do not write over it.**
    pub fn load_battery(&mut self, data: &[u8]) -> Result<(), String> {
        if forge_state::check(data)? != [*KeptData::TAG] {
            return Err("this is not the PIF's save".into());
        }
        let mut io = StateIo::load(data.to_vec());
        let mut kept = KeptData::default();
        kept.section(&mut io);
        if let Some(why) = io.failed() {
            return Err(format!("the save cannot be read: {why}"));
        }
        if kept.eeprom.len() > eeprom::SIZE {
            return Err("the save has more than the EEPROM holds".into());
        }
        self.eeprom.found = kept.found;
        self.eeprom.memory.fill(0xFF);
        self.eeprom.memory[..kept.eeprom.len()].copy_from_slice(&kept.eeprom);
        self.clock.kept = kept.clock;
        self.clock.kept.check();
        self.changes += 1;
        Ok(())
    }

    /// A number that is another one when [`Pif::battery`] could be, but for the time that goes by. Loading a state also
    /// changes it.
    #[must_use]
    pub const fn battery_changes(&self) -> u64 {
        self.changes
    }
}

impl Default for Pif {
    fn default() -> Self {
        Self::new()
    }
}

/// What is in the battery data.
#[derive(Debug, Default)]
struct KeptData {
    found: EepromFound,
    eeprom: Vec<u8>,
    clock: clock::Kept,
}

impl KeptData {
    const TAG: &[u8; 4] = b"PSAV";

    fn section(&mut self, io: &mut StateIo) {
        io.section(*Self::TAG, 1, |io, _| {
            io.io(&mut self.found);
            io.blob(&mut self.eeprom);
            io.io(&mut self.clock);
        });
    }
}

impl Stateful for Pif {
    /// All that a game can see or change, with what is plugged in and the paks' data. The counts and the counters for
    /// what is kept are not in it. **So the app first keeps a copy of [`Pif::battery`] and of each pak's data.** What the state
    /// had plugged in is plugged in after it, and the app can change that.
    fn state(&mut self, io: &mut StateIo) {
        let Self {
            ram,
            channels,
            cic,
            booting,
            frozen,
            pressed,
            warning,
            waits_for_button,
            warning_at,
            grace_ends,
            nmi_at,
            boot_ends,
            ports,
            eeprom,
            clock,
            changes,
            counts: _,
        } = self;
        io.section(*b"PIF ", 1, |io, _| {
            io.io(ram);
            io.io(channels);
            io.io(cic);
            for flag in [booting, frozen, pressed, warning, waits_for_button] {
                io.io(flag);
            }
            for time in [warning_at, grace_ends, nmi_at, boot_ends] {
                io.io(time);
            }
            io.io(ports);
            io.io(eeprom);
            io.io(clock);
        });
        if io.loading() {
            clock.check();
            ports.iter_mut().for_each(Port::replaced);
            *changes += 1;
        }
    }
}
