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
/// our own program 2 (`tools/console/m2.c`) read at its own start on one console, the owner's (n64-bench/console/m2-2026-12-01.txt), after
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
    /// What to keep with the save. Only a trial that passed is kept.
    #[must_use]
    pub fn to_keep(self, game: &str) -> Option<KeptCic> {
        (self.by == ChosenBy::Trial).then(|| KeptCic { game: game.into(), cic: self.cic })
    }
}

/// Finds out which chip a cartridge has: the player's setting, then what was kept for this game, then trials. **No game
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
    match Cic::CANDIDATES.into_iter().find(|&cic| trial(cic) == Trial::Passed) {
        Some(cic) => Choice { cic, by: ChosenBy::Trial },
        None => Choice { cic: Cic::C6102, by: ChosenBy::Nobody },
    }
}
