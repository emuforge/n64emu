//! How a game starts: the security chips (CIC), the regions, the state in which a game's own boot code (IPL3) begins, and
//! how the console finds out which chip a cartridge has.
//!
//! **There is no program of the PIF, the CIC or the maker's boot code here, and no checksum of boot code.** What is known
//! of the state is from n64brew's PIF-NUS and CIC-NUS, which the project's owner allowed although these two rest on the chips'
//! programs in part, and from what **libdragon's own IPL3 expects** (Unlicense, commit `f26e1c16`). libdragon does not say where
//! it has that from, and **it is not proof of what the console does.** Nothing here was compared with a console.
//! What is not known is in one place, [`Unknown`].

use forge_state::{StateIo, Stateful, state_enum, state_struct};

/// A kind of security chip, by the boot code that goes with it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cic {
    /// 6101. It has the same seed as 6102.
    C6101,
    /// 6102, and 7101 for PAL, whose boot code is the same.
    #[default]
    C6102,
    /// 7102. It has the same seed too.
    C7102,
    /// 6103 and 7103.
    C6103,
    /// 6105 and 7105.
    C6105,
    /// 6106 and 7106.
    C6106,
}
state_enum!(Cic { C6101, C6102, C7102, C6103, C6105, C6106 });

impl Cic {
    /// What [`choose`] tries, in this order.
    ///
    /// Each of the four seeds is there once, as chips with the same one cannot be told apart this way. 6102 is first, as
    /// n64brew's CIC-NUS page says that about 88% of the commercial games have it (or 7101). That makes the search
    /// faster. **The others are in the order of their numbers, and nothing else speaks for it.** Where more than one
    /// passes, this order also decides which one it is.
    pub const CANDIDATES: [Self; 4] = [Self::C6102, Self::C6103, Self::C6105, Self::C6106];

    /// The seed for the checksums of IPL2 and IPL3. All known chips have the same one for both (n64brew, PIF-NUS).
    #[must_use]
    pub const fn seed(self) -> u8 {
        match self {
            Self::C6101 | Self::C6102 | Self::C7102 => 0x3F,
            Self::C6103 => 0x78,
            Self::C6105 => 0x91,
            Self::C6106 => 0x85,
        }
    }

    /// The checksum of the boot code that the chip expects (n64brew, PIF-NUS). **Nothing here uses it:** no source that is
    /// allowed says how it is calculated.
    #[must_use]
    pub const fn checksum(self) -> [u8; 6] {
        match self {
            Self::C6101 => [0x45, 0xCC, 0x73, 0xEE, 0x31, 0x7A],
            Self::C6102 => [0xA5, 0x36, 0xC0, 0xF1, 0xD8, 0x59],
            Self::C7102 => [0x44, 0x16, 0x0E, 0xC5, 0xD9, 0xAF],
            Self::C6103 => [0x58, 0x6F, 0xD4, 0x70, 0x98, 0x67],
            Self::C6105 => [0x86, 0x18, 0xA4, 0x5B, 0xC2, 0xD3],
            Self::C6106 => [0x2B, 0xBA, 0xD4, 0xE6, 0xEB, 0x74],
        }
    }

    /// Its name, in this region. Where two chips have the same boot code, **only the region tells them
    /// apart, which is a guess** for MPAL, and for a cartridge whose own region is not known.
    #[must_use]
    pub const fn name(self, region: Region) -> &'static str {
        match (self, region) {
            (Self::C6101, _) => "6101",
            (Self::C7102, _) => "7102",
            (Self::C6102, Region::Pal) => "7101",
            (Self::C6103, Region::Pal) => "7103",
            (Self::C6105, Region::Pal) => "7105",
            (Self::C6106, Region::Pal) => "7106",
            (Self::C6102, _) => "6102",
            (Self::C6103, _) => "6103",
            (Self::C6105, _) => "6105",
            (Self::C6106, _) => "6106",
        }
    }
}

/// The console's region. **It is the console's and not the cartridge's,** and a real cartridge starts only on a
/// console that fits its chip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Region {
    /// Japan and North America.
    #[default]
    Ntsc,
    /// Europe and Australia.
    Pal,
    /// Brazil.
    Mpal,
}
state_enum!(Region { Ntsc, Pal, Mpal });

impl Region {
    /// The console that fits a cartridge, by the byte at 3Eh of its ROM (`n64-cart`'s `Rom::region_letter`). The player's
    /// setting always wins over it.
    ///
    /// **It is a guess that rests on a count:** for 1,189 files, that byte and the region in the file's name were
    /// compared. `docs/hw/controllers-and-pif.md` has the numbers. It is also a guess that the TV standard of the
    /// country is the console's, above all for B (Brazil), which 3 files have. Any other byte is NTSC.
    #[must_use]
    pub const fn auto(letter: u8) -> Self {
        match letter {
            b'P' | b'D' | b'F' | b'I' | b'S' | b'U' | b'X' | b'Y' => Self::Pal,
            b'B' => Self::Mpal,
            // J, E, G and A are NTSC, and it is the default for the rest.
            _ => Self::Ntsc,
        }
    }

    /// Its number, as libdragon's IPL3 passes it on (its README, lines 147 to 149).
    const fn number(self) -> u64 {
        match self {
            Self::Pal => 0,
            Self::Ntsc => 1,
            Self::Mpal => 2,
        }
    }
}

/// The PI's settings for domain 1, as its registers have them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PiSettings {
    /// `PI_BSD_DOM1_LAT`.
    pub latency: u8,
    /// `PI_BSD_DOM1_PWD`.
    pub pulse: u8,
    /// `PI_BSD_DOM1_PGS`.
    pub page: u8,
    /// `PI_BSD_DOM1_RLS`.
    pub release: u8,
}

impl PiSettings {
    /// Takes them from the ROM's first four bytes. n64brew's `Parallel_Interface` says that IPL2 does so, and that
    /// all official ROMs have 64, 18, 7 and 3. With the usual bytes, 80 37 12 40, that gives their places.
    #[must_use]
    pub const fn from_rom(first_bytes: [u8; 4]) -> Self {
        let [_, release_and_page, pulse, latency] = first_bytes;
        Self { latency, pulse, page: release_and_page & 15, release: release_and_page >> 4 & 3 }
    }
}

/// **Everything at the start of IPL3 that no source gives, in one place.** It is fixed, so that each start is the same.
/// The default is 0 for all of it but t3 ([`T3`]), the stack pointer ([`STACK`]) and Status ([`STATUS`]), which are guesses. Other values can be tried here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unknown {
    /// The processor's registers. Those that are known are not taken from here ([`Begin::known`]).
    pub registers: [u64; 32],
    /// The first 64 bytes of the RSP's DMEM, before the boot code.
    pub dmem: [u8; 64],
    /// The RSP's IMEM. On the console, the PIF's own boot program (IPL2) is there. We have no part of it.
    pub imem: [u8; 4096],
    /// The PIF's RAM. n64brew says that the region and the seeds are at 24h to 27h, but not how.
    pub pif_ram: [u8; 64],
    /// The processor's COP0 registers, by their numbers. **`None` leaves one as the processor's crate has it after a cold reset,** which is
    /// what NEC's manual gives, or 0 where it says that it is undefined. That this is what IPL3 finds is a guess: the PIF's own boot program
    /// runs before it, and none of it is known. It is for trying values. The default has a value for Status only ([`STATUS`]).
    pub cop0: [Option<u64>; 32],
}

/// Where the boot code starts: [`Begin::pc`]. A guess, which that field explains.
pub const ENTRY: u64 = 0xFFFF_FFFF_A400_0040;

/// **The stack pointer (register 29) at the start of IPL3: a guess, `A4001FF0`, near the end of IMEM.** No source gives it. The evidence,
/// found by the developer program on the owner's files (`--registers` and `--unknown-register`), by addresses and counts only:
/// - One game's own boot code (Super Mario 64, USA) uses it at its 12th access. With 0, the access misses the TLB and the processor goes to the
///   vector at `1FC00200`. With `A4000FF0`, `A4001FF0` and `A4001FFC`, it goes on, so any value in DMEM or IMEM did for that game.
/// - **The boot code of the 6105** (the same in 43 of the owner's files, Zelda: Ocarina of Time among them) reads at sp − FF0h in its second
///   instruction, and then walks on from there word by word. With `A4001FF0`, that is IMEM's first word, `04001000`. With `A4001FFC`,
///   `A4001FE0`, `A4001F00` and `A4000FF0`, the first read was at `0400100C`, `04000FF0`, `04000F10` and `04000000`. That the walk
///   begins at the start of a memory with this value, and nowhere near one with the others, speaks for it. It is not proof.
pub const STACK: u64 = 0xFFFF_FFFF_A400_1FF0;

/// **t3 (register 11) at the start of IPL3: a guess, the boot code's own address, [`ENTRY`].** No source gives it, and only the boot code of
/// the 6105 was seen to use it before it sets it. The evidence, from the developer program on the owner's files, by addresses only:
/// - With 0, that boot code's third instruction misses the TLB at `BadVAddr` 44h, so it reads at t3 + 44h. `--registers` names t3 as the
///   register that changes its first access.
/// - With `A4000040`, that read is at DMEM 84h. The boot code's instructions that ran are those from 40h to 80h, and its loop then reads
///   on from 84h, one word for each word of IMEM that it reads. So the data that it reads begins right after its own code, which is what
///   code that finds its data by its own address would do.
/// - The boot code of the 6102, which most games have, gives the same accesses with any value: t3 is not used there before it is set.
///
/// It does not make a 6105 game start: that boot code needs what is in IMEM (`docs/hw/controllers-and-pif.md`).
pub const T3: u64 = ENTRY;

/// **Status (COP0 register 12) at the start of IPL3: `34000000h`, CU0, CU1 and FR set, and all else clear (BEV and ERL too).** It is what
/// our own program 2 (`tools/console/m2.c`) read at its own start on one console, the owner's (record `m2-2026-12-01`), after
/// libdragon's IPL3 (release r10). **That the IPL3 found the same is a guess:** in n64emu, that IPL3 changes no bit of Status from its start
/// to our program's, with this value and with the others that were tried, so it would have had to take another way on the console. Program 1
/// (`tools/console/m1.c`) showed before that CU1 has to be set: without it, that IPL3 takes Coprocessor Unusable at its first instruction of
/// the FPU (`A4000608h`), and with CU1 but without FR it later runs where there is no memory (`7FFFF818h`). What games' own boot code finds
/// is not known, and they are checked on a sample.
pub const STATUS: u64 = 0x3400_0000;

impl Default for Unknown {
    fn default() -> Self {
        let mut registers = [0; 32];
        registers[11] = T3;
        registers[29] = STACK;
        let mut cop0 = [None; 32];
        cop0[12] = Some(STATUS);
        Self { registers, dmem: [0; 64], imem: [0; 4096], pif_ram: [0; 64], cop0 }
    }
}

/// What a register's value at the start rests on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Known {
    /// No source gives it, so it is from [`Unknown`].
    No,
    /// It is always 0.
    Always,
    /// **It is what libdragon's IPL3 expects,** which does not say where it has that from.
    Libdragon,
}

/// The state in which a game's boot code begins.
#[derive(Clone, Debug, PartialEq)]
pub struct Begin {
    /// The processor's address. **A guess:** n64brew says that the boot code is copied to DMEM from 40h of the ROM, and
    /// not where to. This is the same place in DMEM. It fits libdragon's IPL3, which is made for DMEM at A4000000h with the
    /// 64-byte header first (`ipl3_prod.ld`, lines 8 and 15 to 19, and `ipl3.c`, line 105). But that does not prove it: the
    /// word at 40h there is not needed to start, so a start at 44h would work for it too.
    pub pc: u64,
    /// Its registers. s6 (22) has the seed. That its other bits are 0 is a guess.
    pub registers: [u64; 32],
    /// What each register rests on.
    pub known: [Known; 32],
    /// The PI's settings for domain 1, which IPL2 took from the ROM. Nothing says what domain 2 has.
    pub pi: PiSettings,
    /// The RSP's DMEM, with the boot code.
    pub dmem: [u8; 4096],
    /// Its IMEM.
    pub imem: [u8; 4096],
    /// The PIF's RAM, for [`crate::PowerOn::ram`]. After a reset, it is not known what is there, so it
    /// is left as it was (a guess).
    pub pif_ram: [u8; 64],
    /// COP0's registers, where [`Unknown::cop0`] has a value for one.
    pub cop0: [Option<u64>; 32],
}

/// The start of a game's boot code, after power-on or a reset (the NMI). `rom` is the game's data, of which the first 1000h
/// bytes are used. What is missing is 0.
///
/// The rest is the console's: the RDRAM is not set up after power-on (`RI_SELECT` is 0 then, as libdragon's IPL3 expects
/// in `ipl3.c`, line 278), and a reset leaves the RCP as it is (n64brew, PIF-NUS). Other registers are not known.
#[must_use]
pub fn begin(cic: Cic, region: Region, reset: bool, rom: &[u8], unknown: &Unknown) -> Begin {
    let mut registers = unknown.registers;
    let mut known = [Known::No; 32];
    (registers[0], known[0]) = (0, Known::Always);
    // s3 to s6, lines 84 to 90 of its `ipl3.c`: a cartridge, the region, the kind of reset, and the seed. s7 has a version,
    // whose value it does not say.
    let flags = [0, region.number(), u64::from(reset), u64::from(cic.seed())];
    for (n, flag) in (19..).zip(flags) {
        (registers[n], known[n]) = (flag, Known::Libdragon);
    }
    let byte = |n: usize| rom.get(n).copied().unwrap_or(0);
    Begin {
        pc: ENTRY,
        registers,
        known,
        pi: PiSettings::from_rom([byte(0), byte(1), byte(2), byte(3)]),
        dmem: std::array::from_fn(|n| unknown.dmem.get(n).copied().unwrap_or_else(|| byte(n))),
        imem: unknown.imem,
        pif_ram: unknown.pif_ram,
        cop0: unknown.cop0,
    }
}

/// How long one candidate may run, in cycles: 5 seconds, after which the PIF stops a game that
/// did not end the boot (n64brew, PIF-NUS, and libdragon's `cleanup.c`, lines 27 to 30).
pub const TRIAL_CYCLES: u64 = crate::BOOT_CYCLES;

/// How the trial of one candidate ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trial {
    /// The game ended the boot ([`crate::Pif::boot_ended`]).
    Passed,
    /// The processor can never go on: it is in a loop that goes back to exactly the same state, and nothing from
    /// outside can change that. **Where it is does not count.**
    NeverGoesOn,
    /// [`TRIAL_CYCLES`] are over.
    TimeIsUp,
    /// **The boot code read a word of IMEM before anything wrote it.** On the console, IMEM then has the PIF's own boot program (IPL2,
    /// n64brew's PIF-NUS), which n64emu does not have, so no seed can make this boot code run here. The trial ends there.
    NeedsIpl2,
}

/// Who chose the chip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChosenBy {
    /// The player's setting.
    Setting,
    /// An earlier trial, which was kept.
    Kept,
    /// A trial that passed now.
    Trial,
    /// **No candidate passed,** so it is 6102. The player should be told, as the game probably does not start.
    Nobody,
    /// **No candidate passed, and the boot code needs IPL2** ([`Trial::NeedsIpl2`]), so it is a 6105: of the known chips, only the 6105's boot
    /// code is said to use the RSP at boot (n64brew's CIC-NUS), and in the owner's files only it was seen to read IMEM. The game starts with our
    /// own start ([`OwnStart`]). **That a boot code which does this is a 6105's is a guess,** from that page and those files.
    NeedsIpl2,
}

/// Which chip the cartridge has, and who says so.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Choice {
    /// The chip.
    pub cic: Cic,
    /// Who chose it.
    pub by: ChosenBy,
}

/// The result of a trial, to keep with the save. It counts only for the game with this id.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeptCic {
    /// The game's id.
    pub game: String,
    /// The chip that passed.
    pub cic: Cic,
}
state_struct!(KeptCic { game, cic });

impl KeptCic {
    /// Saves or loads it, in a section of its own.
    pub fn section(&mut self, io: &mut StateIo) {
        io.section(*b"KCIC", 1, |io, _| self.state(io));
    }
}

impl Choice {
    /// What to keep with the save. Only what trials found is kept.
    #[must_use]
    pub fn to_keep(self, game: &str) -> Option<KeptCic> {
        matches!(self.by, ChosenBy::Trial | ChosenBy::NeedsIpl2)
            .then(|| KeptCic { game: game.into(), cic: self.cic })
    }
}

/// Finds out which chip a cartridge has: the player's setting, then what was kept for this game, then trials. When no trial passes but
/// a boot code needs IPL2 ([`Trial::NeedsIpl2`]), it is a 6105 ([`ChosenBy::NeedsIpl2`]). **No game
/// is recognised, and no boot code is read:** the boot code of a cartridge checks its ROM with the chip's seed itself, and
/// stops when it is another one, as it does on the console.
///
/// `trial` runs one candidate on a console of its own, from power-on, for at most [`TRIAL_CYCLES`]. **It touches nothing
/// of the player's:** it uses [`crate::Pif::for_trial`], a new `n64_cart::Cart` with the same ROM, and [`crate::NoPads`].
/// So it is the same each time. It is called for [`Cic::CANDIDATES`] in order, until one passes. More than
/// one could, such as for homebrew that checks nothing: **that the first one wins is a choice of ours.**
///
/// **It was not tested with a game** that one that gets the right seed ends the boot in time.
pub fn choose(
    setting: Option<Cic>,
    game: &str,
    kept: Option<&KeptCic>,
    mut trial: impl FnMut(Cic) -> Trial,
) -> Choice {
    if let Some(cic) = setting {
        return Choice { cic, by: ChosenBy::Setting };
    }
    if let Some(kept) = kept.filter(|k| k.game == game) {
        return Choice { cic: kept.cic, by: ChosenBy::Kept };
    }
    let mut needs_ipl2 = false;
    for cic in Cic::CANDIDATES {
        match trial(cic) {
            Trial::Passed => return Choice { cic, by: ChosenBy::Trial },
            Trial::NeedsIpl2 => needs_ipl2 = true,
            Trial::NeverGoesOn | Trial::TimeIsUp => {}
        }
    }
    if needs_ipl2 {
        Choice { cic: Cic::C6105, by: ChosenBy::NeedsIpl2 }
    } else {
        Choice { cic: Cic::C6102, by: ChosenBy::Nobody }
    }
}

// Our own start

/// Where the game starts, and where its first megabyte goes, for each kind of boot code: n64brew's CIC-NUS ("Game Entrypoint") and
/// ROM_Header ("Boot Address"). A 7102's address is fixed, and the others take the header's word at 8, less 1 or 2 MiB for some.
#[must_use]
pub fn entry(cic: Cic, rom: &[u8]) -> u64 {
    let word = rom_word(rom, 8);
    let address = match cic {
        Cic::C7102 => 0x8000_0480,
        Cic::C6103 => word.wrapping_sub(0x10_0000),
        Cic::C6106 => word.wrapping_sub(0x20_0000),
        Cic::C6101 | Cic::C6102 | Cic::C6105 => word,
    };
    // A 32-bit address, as the processor has it in its 64 bits
    address as i32 as u64
}

/// **What a game's boot code (IPL3) leaves when it jumps to the game, done by n64emu itself: "our own start".** It is for the games
/// whose boot code cannot run here (the 6105's, which needs the maker's program in IMEM), and for developers.
///
/// It was found by comparing, in n64emu, what the boot code of the 6102, 6103 and 6106 leaves with what this leaves, by hashes and the
/// names of registers, without looking at any code or value of theirs (`docs/hw/controllers-and-pif.md`, "Our own start").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OwnStart {
    /// Where the processor goes: the game's entry ([`entry`]).
    pub entry: u64,
    /// The bytes of the ROM that are copied into RDRAM, from this offset of the ROM.
    pub copy_from: usize,
    /// To this physical address.
    pub copy_to: u32,
    /// How many.
    pub copy_length: usize,
    /// The processor's registers.
    pub registers: [u64; 32],
    /// COP0's registers that are given.
    pub cop0: [Option<u64>; 32],
    /// The RSP's DMEM.
    pub dmem: [u8; 4096],
    /// Its IMEM.
    pub imem: [u8; 4096],
    /// The RSP's scalar registers that are given, by number. The others stay as they are.
    pub rsp_scalar: Vec<(usize, u32)>,
    /// Its vector registers that are given, by number, with their eight elements from element 0 on.
    pub rsp_vector: Vec<(usize, [u16; 8])>,
    /// The PI's settings for domain 1.
    pub pi: PiSettings,
    /// The PIF's RAM.
    pub pif_ram: [u8; 64],
    /// Words in RDRAM besides the copy: a physical address, and its value.
    pub words: Vec<(u32, u32)>,
    /// How RDRAM and its interface are set up ([`Rdram`]).
    pub rdram: Rdram,
    /// How many bytes the MI's repeated writes have, minus one, as the set-up leaves it.
    pub mi_repeat: u32,
    /// The PI's address registers, as the copy leaves them: `PI_DRAM_ADDR` and `PI_CART_ADDR`.
    pub pi_addresses: (u32, u32),
    /// How many cycles of the processor pass before the game begins ([`WAIT`]).
    pub wait: u64,
    /// The ROM's first 64 bytes, for [`OwnStart::try_value`].
    header: [u8; 64],
}

/// A word of the ROM, or 0 where it has none.
fn rom_word(rom: &[u8], at: usize) -> u32 {
    rom.get(at..at + 4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// **How long our own start takes, in cycles of the processor: a guess.** It is about how long the 6102's boot code takes in n64emu (32.5 to
/// 32.9 million cycles in 120 games, about 0.35 s), so that a game begins at about the same time as with its own. How long the 6105's
/// takes is not known.
pub const WAIT: u64 = 32_600_000;

/// How our own start leaves RDRAM's chips and its interface (RI). The chips are those of 2 MiB, which all known consoles have, one after
/// the other from address 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rdram {
    /// Each chip's Delay register.
    pub delay: u32,
    /// Each chip's Mode register, as it is written.
    pub mode: u32,
    /// Each chip's RasInterval register.
    pub ras_interval: u32,
    /// Each chip's RefRow register.
    pub ref_row: u32,
    /// `RI_MODE`, `RI_CONFIG`, `RI_SELECT`, `RI_REFRESH`, `RI_LATENCY` and `RI_ERROR`.
    pub ri: [u32; 6],
}

impl OwnStart {
    /// **For developers:** changes one part of it by its name, to try another value: `wait`, `chip_delay`, `chip_mode`, `chip_ras_interval`,
    /// `chip_ref_row`, `ri_mode`, `ri_config`, `ri_select`, `ri_refresh`, `ri_latency`, `ri_error`, `mi_repeat`, `pi_dram`, `pi_cart`,
    /// `entry`, `copy_to`, `dmem_zero` (zeros in DMEM, from the upper 16 bits of the value, as many as its lower 16 bits), a processor register as `rN`, or a word of RDRAM as `word:ADDRESS` (a physical address, given in hex).
    /// It says whether there is such a part.
    pub fn try_value(&mut self, name: &str, value: u64) -> bool {
        let word = value as u32;
        let rdram = &mut self.rdram;
        match name {
            "wait" => self.wait = value,
            "chip_delay" => rdram.delay = word,
            "chip_mode" => rdram.mode = word,
            "chip_ras_interval" => rdram.ras_interval = word,
            "chip_ref_row" => rdram.ref_row = word,
            "ri_mode" => rdram.ri[0] = word,
            "ri_config" => rdram.ri[1] = word,
            "ri_select" => rdram.ri[2] = word,
            "ri_refresh" => rdram.ri[3] = word,
            "ri_latency" => rdram.ri[4] = word,
            "ri_error" => rdram.ri[5] = word,
            "mi_repeat" => self.mi_repeat = word,
            "pi_dram" => self.pi_addresses.0 = word,
            "pi_cart" => self.pi_addresses.1 = word,
            "entry" => self.entry = value,
            "copy_to" => self.copy_to = word,
            "header_word" => {
                // The header's entry, as it is, in RDRAM: a word there with this value
                let address = rom_word(&self.header, 8) & 0x1FFF_FFFF;
                self.words.retain(|&(at, _)| at != address);
                self.words.push((address, word));
            }
            "header_word_rom" => {
                let address = rom_word(&self.header, 8) & 0x1FFF_FFFF;
                self.words.retain(|&(at, _)| at != address);
                self.words.push((address, rom_word(&self.header, 8)));
            }
            "pi_dram_header" => {
                self.pi_addresses.0 = (rom_word(&self.header, 8) & 0x1FFF_FFFF).wrapping_add(word)
            }
            "dmem_zero" => {
                let (from, length) = ((word >> 16) as usize, (word & 0xFFFF) as usize);
                let Some(part) = self.dmem.get_mut(from..from.saturating_add(length)) else {
                    return false;
                };
                part.fill(0);
            }
            _ => {
                let number = |prefix| name.strip_prefix(prefix).and_then(|n| n.parse().ok());
                if let Some(number) = number("rsp_r") {
                    // The first one is always 0
                    if !(1..32).contains(&number) {
                        return false;
                    }
                    self.rsp_scalar.retain(|&(n, _)| n != number);
                    self.rsp_scalar.push((number, word));
                } else if let Some(number) = number("rsp_v") {
                    // The value is element 0, and the others are 0
                    if number >= 32 {
                        return false;
                    }
                    self.rsp_vector.retain(|&(n, _)| n != number);
                    self.rsp_vector.push((number, [value as u16, 0, 0, 0, 0, 0, 0, 0]));
                } else if let Some(number) =
                    name.strip_prefix('r').and_then(|n| n.parse::<usize>().ok())
                {
                    let Some(register) = self.registers.get_mut(number) else { return false };
                    *register = value;
                } else if let Some(address) = name.strip_prefix("word:") {
                    let Ok(address) = u32::from_str_radix(address.trim_start_matches("0x"), 16)
                    else {
                        return false;
                    };
                    self.words.retain(|&(at, _)| at != address);
                    self.words.push((address, word));
                } else {
                    return false;
                }
            }
        }
        true
    }
}

/// The six bits of an RDRAM chip's current control in its Mode register (n64brew, RDRAM: bits 6, 14, 22, 7, 15 and 23, from the lowest).
const fn spread_current(current: u32) -> u32 {
    (current & 1) << 6
        | (current >> 1 & 1) << 14
        | (current >> 2 & 1) << 22
        | (current >> 3 & 1) << 7
        | (current >> 4 & 1) << 15
        | (current >> 5 & 1) << 23
}

/// **What the 6105's boot code leaves at the game's entry, as a console showed it** (`tools/console/entry-dump`, run on 2026-12-04 on the
/// owner's NTSC console with the Expansion Pak, after a power-on and after a reset, with Donkey Kong 64's boot code). Every word that it wrote
/// to RDRAM was found by filling RDRAM with a pattern before the reset. **What is copied comes from the game's own ROM, and nothing is
/// built in.** Registers that depend on the checksum of the game's first megabyte (a1, a2, t2, t4, t6, t8 and t9) stay as they are, and HI
/// and LO are not set: their values are not known without the boot code's checksum.
fn after_6105(
    rom: &[u8],
    registers: &mut [u64; 32],
    dmem: &mut [u8; 4096],
    words: &mut Vec<(u32, u32)>,
) {
    // RDRAM 4h to 337h: the boot code's bytes from 554h to 887h of the ROM (300h to 318h are then the flags, which the caller writes)
    for at in (4..0x338).step_by(4) {
        words.push((at, rom_word(rom, at as usize + 0x550)));
    }
    // 24 pairs of words from 2FB1F0h, FF0h apart: the boot code's bytes from 738h to 7F7h, 8 at a time (the RSP's DMA wrote them)
    for pair in 0..24 {
        let (at, from) = (0x2F_B1F0 + pair * 0xFF0, 0x738 + pair as usize * 8);
        words.push((at, rom_word(rom, from)));
        words.push((at + 4, rom_word(rom, from + 4)));
    }
    // DMEM has A4002000h in every word
    for word in dmem.as_chunks_mut::<4>().0 {
        *word = 0xA400_2000_u32.to_be_bytes();
    }
    let sign = |word: u32| i64::from(word as i32) as u64;
    for (number, value) in [
        (1, sign(0xA460_0000)),
        (2, 0),
        (3, 0),
        (4, 0),
        // a3: the first half of the header's check code, at 10h
        (7, sign(rom_word(rom, 0x10))),
        (8, sign(0xA400_2000)),
        // t1: the game's entry (80000400h in the measurement)
        (9, sign(rom_word(rom, 8))),
        (11, sign(0xB000_0000)),
        (13, 0x20),
        (15, sign(0xA000_02FF)),
        (16, 0x400),
        (17, sign(0xA3F0_8000)),
        (18, 0x78_0000),
        (22, sign(0xA000_0200)),
        (27, 1),
        (28, 8),
        (29, sign(0xA400_1FF0)),
        (30, sign(0xA400_1F90)),
        (31, sign(0xA400_2000)),
    ] {
        registers[number] = value;
    }
}

/// The RSP's registers that are given, by number: scalar ones, and vector ones with their eight elements.
type RspRegisters = (Vec<(usize, u32)>, Vec<(usize, [u16; 8])>);

/// **Five registers that the RSP has after a 6105's boot. None was measured on a console.**
///
/// In the first task, the RSP's boot program of 6105 games tests them and changes 8 bytes of itself in RDRAM. When one does not fit, it
/// becomes a program that writes to RDRAM by DPC_CLOCK in later tasks. Which values fit was found by trying values on n64emu's exact RSP
/// (docs/hw/controllers-and-pif.md). Only scalar 5 is a guess within a range.
fn rsp_after_6105(rom: &[u8]) -> RspRegisters {
    let scalar = vec![
        // **Supported:** one value fits each of 4 and 6, and it is the word of the boot code at this place in all four games that were looked
        // at. The second is also at 530h and 6D0h
        (4, rom_word(rom, 0x40)),
        (6, rom_word(rom, 0x520)),
        // **Supported:** the only value that fits. Where the boot has it from is not known
        (11, 0x3D8),
        // **A guess within what fits,** 4C000h to 4FFFFh: the middle
        (5, 0x4_E000),
    ];
    // **Supported:** the program tests the sum of the eight elements, and what fits is another range in each game. This one rule gives a sum
    // within it in all seven releases of Jet Force Gemini and Mickey's Speedway USA, and not in Majora's Mask outside of Japan. How the sum is
    // spread over the elements is a guess
    (scalar, vec![(13, sums_of_first_4_kib(rom))])
}

/// The game's first 4 KiB, ROM 1000h to 1FFFh, added up as a vector register would: element i is the sum, in 16 bits, of the halfwords i, i + 8,
/// i + 16 and so on. What a short ROM does not have is 0.
fn sums_of_first_4_kib(rom: &[u8]) -> [u16; 8] {
    let mut sums = [0u16; 8];
    for at in (0x1000..0x2000).step_by(2) {
        let byte = |at: usize| rom.get(at).copied().unwrap_or(0);
        let sum = &mut sums[at / 2 % 8];
        *sum = sum.wrapping_add(u16::from_be_bytes([byte(at), byte(at + 1)]));
    }
    sums
}

/// Our own start, for this chip, region and memory. `rom` is the game's data. `reset` is after the NMI.
#[must_use]
pub fn own_start(
    cic: Cic,
    region: Region,
    reset: bool,
    rom: &[u8],
    memory: u32,
    unknown: &Unknown,
) -> OwnStart {
    // **Each value below was a guess that was tried against the boot code of the 6102, 6103 and 6106 in n64emu, by names and hashes only**
    // (docs/hw/controllers-and-pif.md, "Our own start"). Where it rests on more than that, the comment says so. For the 6105, what a console's
    // boot leaves is added on top (`after_6105`, measured), and the rest is the 6102's.
    let mut begin = begin(cic, region, reset, rom, unknown);
    // The registers stay as at the boot code's start: sp, s3 to s7 and Status were the same at the entry. DMEM has zeros from 40h on
    begin.dmem[0x40..].fill(0);
    // n64brew's CIC-NUS and ROM_Header: the first megabyte after the boot code goes to the game's entry
    let entry = entry(cic, rom);
    let copy_to = entry as u32 & 0x1FFF_FFFF;
    let large = memory > 4 << 20;
    // n64brew's RDRAM page, step 11: 63634h and a bit for each chip of 2 MiB from bit 19 on. Bit 16 changes with each refresh: the
    // boot code leaves it set with 8 MiB and clear with 4 MiB, as it turns refresh on at another time
    let chips = (1 << (memory >> 21).min(16)) - 1;
    let refresh = 0x6_3634 | chips << 19 | u32::from(large) << 16;
    let mut registers = begin.registers;
    let mut dmem = begin.dmem;
    let mut words = Vec::new();
    if cic == Cic::C6105 {
        // **Measured on a console** for the 6105 (tools/console/entry-dump): what the real boot leaves at the game's entry
        after_6105(rom, &mut registers, &mut dmem, &mut words);
    }
    let (rsp_scalar, rsp_vector) =
        if cic == Cic::C6105 { rsp_after_6105(rom) } else { RspRegisters::default() };
    // The TV type, s3, the cartridge's address through KSEG1 (Memory map), the reset, and s7. 31Ch is not written
    words.extend([
        (0x300, begin.registers[20] as u32),
        (0x304, begin.registers[19] as u32),
        (0x308, 0xB000_0000),
        (0x30C, begin.registers[21] as u32),
        (0x314, begin.registers[23] as u32),
        // n64brew's RDRAM page: the boot code keeps the memory's size at 318h, and the 6105's also at 3F0h (measured: after a power-on
        // only; after a reset, it copies 3F0h to 318h, which is the same here, as our start wrote 3F0h before)
        (0x318, memory),
    ]);
    if cic == Cic::C6105 {
        // Measured: the chip's number, 6105
        words.push((0x310, 6105));
        if !reset {
            words.push((0x3F0, memory));
        }
    }
    OwnStart {
        entry,
        copy_from: 0x1000,
        copy_to,
        copy_length: 0x10_0000,
        registers,
        cop0: begin.cop0,
        dmem,
        imem: begin.imem,
        rsp_scalar,
        rsp_vector,
        pi: begin.pi,
        pif_ram: begin.pif_ram,
        words,
        rdram: Rdram {
            // n64brew's RDRAM page, steps 5b and 6a
            delay: 0x2838_1808,
            // Turned on, with the current that the boot code finds with n64emu's model of it (`ENOUGH` in the core, a guess)
            mode: 0xC600_0000 | spread_current(44),
            // **Not what the boot code leaves:** it sets it from the chip's type, and no allowed source gives the value
            ras_interval: 0,
            ref_row: 0,
            // RI_MODE: n64brew's RDRAM Interface page's usual mode with both clocks stopping. RI_CONFIG: automatic current. RI_SELECT:
            // what the page says that the boot code sets. RI_LATENCY as after power-on. RI_ERROR: no answer, and above 8 MiB with 8 MiB
            ri: [0x0E, 0x40, 0x14, refresh, 0xF, if large { 5 } else { 1 }],
        },
        // n64brew's RDRAM page, step 5a
        mi_repeat: 0x0F,
        // After the copy, and the boot code's last read of the cartridge, the header's word at 8
        pi_addresses: (copy_to + 0x10_0000, 0x1000_000C),
        wait: WAIT,
        header: std::array::from_fn(|n| rom.get(n).copied().unwrap_or(0)),
    }
}
