//! **Finds out which security chip a cartridge has,** by running its own boot code once with each candidate, on a console of its own.
//! `n64-pif` has the candidates and their order ([`n64_pif::boot::choose`]).
//!
//! A trial has nothing of the player's: no controllers, no save, and always the same time. It needs no GPU, as the RDP's
//! commands only take their time. It passes when the game ends its boot. **It gives up early only when it is certain that the processor can
//! never go on** ([`never_goes_on`]). A wrong chip usually shows in this way, but nothing here knows how any boot code
//! works, or looks at where it is.

use std::sync::Arc;

use n64_cart::{Cart, FlashChip, Parallel, Rom};
use n64_pif::boot::{self, Cic, Trial, Unknown};
use n64_vr4300::{Bus, NO_ANSWER, Size, Vr4300};

use crate::{
    Pad, Region,
    joined::{self, Cpu, Real},
    machine::{Machine, Set},
    no_rdp::NoRdp,
    parts::Rsp,
    time::{Event, NEVER, RCP},
};

/// The console of a trial.
pub(crate) type Scratch = Machine<Real<NoRdp>>;

/// How many instructions a loop can have that [`never_goes_on`] looks at. It is far more than a loop that waits needs.
const LONGEST: usize = 1000;
/// CP0's Status register.
const STATUS: usize = 12;
/// Its bits: IE, EXL, ERL, and all of IM.
const IE: u64 = 1;
const EXL_ERL: u64 = 6;
const IM: u64 = 0xFF00;

/// Runs one trial, from power-on. It also gives how many cycles of the RCP it took.
pub(crate) fn run(
    rom: &Arc<Rom>,
    cic: Cic,
    region: Region,
    size: u32,
    unknown: &Unknown,
) -> (Trial, u64) {
    let begin = boot::begin(cic, region.into(), false, rom.data(), unknown);
    let mut cartridge = Cart::new(rom.clone());
    cartridge.power_on(Parallel::default(), FlashChip::default());
    let state = joined::boot(&begin);
    let mut console = Scratch::new(Set {
        processor: Cpu::default(),
        rsp: joined::KeptRsp::new(n64_rsp::Rsp::new()),
        rdp: NoRdp::new(size),
        cartridge,
        pif: n64_pif::Pif::for_trial(cic, &begin),
        region,
        size,
        fill: 0,
        boot: state.clone(),
        reset: state,
    });
    console.bus.imem_watch = Some(crate::bus::ImemWatch::default());
    let result = finish(&mut console, boot::TRIAL_CYCLES);
    (result, console.bus.rcp.cycle())
}

/// Runs it frame by frame, until it ends in one of the three ways.
fn finish(console: &mut Scratch, limit: u64) -> Trial {
    loop {
        // Only the GPU could fail, and there is none
        if console.run_frame([Pad::default(); 4], false).is_err() {
            return Trial::TimeIsUp;
        }
        if console.bus.rcp.pif.boot_ended() {
            return Trial::Passed;
        }
        if console.bus.imem_watch.as_ref().is_some_and(|watch| watch.read_unknown) {
            return Trial::NeedsIpl2;
        }
        if console.bus.rcp.cycle() >= limit {
            return Trial::TimeIsUp;
        }
        if never_goes_on(console) {
            return Trial::NeverGoesOn;
        }
    }
}

/// **Whether it is certain that the processor can never go on.** It is so when
///
/// - no device does anything that the loop could see: there is no DMA of the PI, SI or RSP, no program of the RSP and no command of
///   the RDP, and the RDP has drawn nothing, as that is not in the memory here;
/// - the processor can take no interrupt, also not its timer's;
/// - and a copy of it goes around a loop twice in exactly the same way ([`loops`]).
///
/// The VI still has its lines and its interrupt, sound can end, and the PIF's limit of 5 seconds can come. None of this helps the
/// loop: it reads only the memory and the RSP's memories, takes no interrupt, and the PIF only stops the processor. **If any of this is not certain, it says no.** That also
/// holds for each loop whose program is in the processor's cache, or that reads a register of a device. It only looks, and changes nothing.
pub(crate) fn never_goes_on(console: &mut Scratch) -> bool {
    if console.processor.processor.is_stopped() {
        // A read that nothing answers. Only a reset helps, and nobody presses it here
        return true;
    }
    // The RDP gets the commands that have started, as it says whether one of them draws
    console.bus.rcp.memory.finish();
    let events = [Event::Rsp, Event::Rdp, Event::Pi, Event::Si, Event::Ai];
    let rcp = &console.bus.rcp;
    let idle = events.iter().all(|&event| rcp.events.time(event) == NEVER)
        && rcp.devices.dpc.next() == NEVER
        && Rsp::<Real<NoRdp>>::next_event(&console.bus.rsp).is_none()
        && Rsp::<Real<NoRdp>>::halted(&console.bus.rsp)
        && !rcp.memory.rdp.drew()
        && rcp.devices.mi.plain();
    let status = console.processor.processor.system(STATUS);
    let quiet = status & IE == 0 || status & EXL_ERL != 0 || status & IM == 0;
    if !idle || !quiet {
        return false;
    }
    // The loop reads what the memories have now. Reading the RSP's changes nothing while it is halted
    let cycle = console.bus.rcp.devices.now / RCP;
    let mut rsp = console.bus.rsp.clone();
    let mut memories: Box<[u8; 0x2000]> = vec![0; 0x2000].into_boxed_slice().try_into().unwrap();
    for (word, address) in
        memories.as_chunks_mut::<4>().0.iter_mut().zip((0x0400_0000..).step_by(4))
    {
        *word = Rsp::read(&mut rsp, cycle, address, &mut console.bus.rcp).to_be_bytes();
    }
    let processor = (*console.processor.processor).clone();
    let straight = console.bus.rcp.devices.bank.chips.straight();
    let ram = if straight { console.memory() } else { &[] };
    loops(processor, Still { rsp: memories, ram, words: Vec::new(), sure: true })
}

/// Memories that nothing changes. Any other use of the bus is noted.
struct Still<'a> {
    /// DMEM and IMEM.
    rsp: Box<[u8; 0x2000]>,
    /// The main memory, or nothing while its chips are not in their places.
    ram: &'a [u8],
    /// Each word that was read. Among them are all instructions, as their program is not in the cache.
    words: Vec<(u32, u32)>,
    /// Only the memories were read.
    sure: bool,
}

impl Still<'_> {
    fn bytes(&mut self, address: u32, length: usize) -> &[u8] {
        let from = address as usize;
        let bytes = if (0x0400_0000..0x0404_0000).contains(&address) {
            let from = from & 0x1FFF;
            self.rsp.get(from..from + length)
        } else {
            self.ram.get(from..from + length)
        };
        if bytes.is_none() {
            self.sure = false;
        }
        bytes.unwrap_or(&[0; 32][..length.min(32)])
    }
}

/// How long each access takes here. It does not matter, as nothing that the loop does depends on time.
const ACCESS: u32 = 10;

impl Bus for Still<'_> {
    fn read(&mut self, _: u64, address: u32, size: Size) -> (u64, u32) {
        let length = match size {
            Size::Byte => 1,
            Size::Half => 2,
            Size::Word => 4,
            // The RSP's memories do not answer this
            Size::Double => {
                self.sure &= address < 0x0400_0000;
                8
            }
        };
        let value = self.bytes(address, length).iter().fold(0, |all, &b| all << 8 | u64::from(b));
        if size == Size::Word {
            self.words.push((address, value as u32));
        }
        if self.sure { (value, ACCESS) } else { (0, NO_ANSWER) }
    }
    fn write(&mut self, _: u64, _: u32, _: Size, _: u64) -> u32 {
        self.sure = false;
        ACCESS
    }
    fn write_masked(&mut self, _: u64, _: u32, _: u64, _: u8) -> u32 {
        self.sure = false;
        ACCESS
    }
    fn read_line(&mut self, _: u64, _: u32, _: &mut [u32]) -> u32 {
        // What it would replace in the cache can be a line that is written back
        self.sure = false;
        NO_ANSWER
    }
    fn write_line(&mut self, _: u64, _: u32, _: &[u32; 4]) -> u32 {
        self.sure = false;
        ACCESS
    }
    fn stop_at(&self) -> u64 {
        u64::MAX
    }
    fn interrupts(&self) -> u8 {
        0
    }
}

/// **An instruction that only uses general registers, HI and LO, the program counter, and what it reads from memory.** It is
/// given as the processor read it. The rest can depend on time (as Count and Random do), or change what is not looked at here.
/// The numbers are those of NEC's manual (chapter 16).
fn is_simple(word: u32) -> bool {
    match word >> 26 {
        // Not SYSCALL, BREAK, SYNC or the traps
        0 => matches!(
            word & 0x3F,
            0 | 2 | 3 | 4 | 6..=9 | 0x10..=0x14 | 0x16..=0x2D | 0x2F | 0x38 | 0x3A..=0x3C
                | 0x3E | 0x3F
        ),
        // Branches, and not the traps
        1 => matches!(word >> 16 & 0x1F, 0..=3 | 0x10..=0x13),
        // Jumps, branches, sums, and loads but for LL, LLD and those of the coprocessors
        2..=0xF | 0x14..=0x1B | 0x20..=0x27 | 0x37 => true,
        _ => false,
    }
}

/// Where a loop is, and the registers that it uses.
type Place = (u64, [u64; 32], (u64, u64));

fn place(processor: &Vr4300) -> Place {
    (processor.pc(), std::array::from_fn(|n| processor.register(n)), processor.hi_lo())
}

/// The processor's program is in a part of the addresses that is never cached, so that the bus shows all of it.
fn is_uncached(processor: &Vr4300) -> bool {
    (0xFFFF_FFFF_A000_0000..0xFFFF_FFFF_C000_0000).contains(&processor.pc())
}

/// Goes around once, until the processor is at the same place in the same way. It gives what was read. It is `None` when that does not
/// happen, or when anything is not certain.
fn once_around(processor: &mut Vr4300, bus: &mut Still<'_>) -> Option<Vec<(u32, u32)>> {
    let start = place(processor);
    bus.words.clear();
    let mut seen = 0;
    for _ in 0..LONGEST {
        let instructions = processor.instructions();
        processor.run(bus, processor.now() + 1);
        let done = processor.instructions() - instructions;
        // One instruction at a time, and an exception is not one
        let simple = bus.words[seen..].iter().all(|&(_, word)| is_simple(word));
        seen = bus.words.len();
        if !bus.sure || !simple || done > 1 || !is_uncached(processor) {
            return None;
        }
        // An instruction that still waits for the bus can look the same before and after
        if done == 1 && place(processor) == start {
            return Some(std::mem::take(&mut bus.words));
        }
    }
    None
}

/// Whether the processor is in a loop that it can never leave. **It has to go around twice from the same place in the same way:**
/// the first time, it can come from somewhere else, such as into the slot after a branch. After that, all that decides what happens next is
/// the same: each instruction that it read, each value, and each register that such instructions use.
fn loops(mut processor: Vr4300, mut bus: Still<'_>) -> bool {
    if !is_uncached(&processor) {
        return false;
    }
    let mut around = || once_around(&mut processor, &mut bus);
    let Some(_) = around() else { return false };
    let (first, second) = (around(), around());
    first.is_some() && first == second
}

#[cfg(test)]
mod tests;
