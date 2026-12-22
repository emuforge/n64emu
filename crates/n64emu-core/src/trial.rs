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

/// For how many steps [`never_goes_on`] follows the processor. A loop of up to a third of that is found, and also one that is that far away.
const STEPS: u32 = 4096;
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
/// - and a copy of it comes back to exactly the same state ([`loops`]).
///
/// The VI still has its lines and its interrupt, sound can end, and the PIF's limit of 5 seconds can come. None of this helps the
/// loop: it reads only the memory and the RSP's memories, takes no interrupt, and the PIF only stops the processor. **If any of this is not
/// certain, it says no.** That also holds for each loop that writes to the memory, that reads a register of a device, or that uses something
/// of the time. It only looks, and changes nothing.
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
    if !idle || !is_quiet(&console.processor.processor) {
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
    loops(processor, Still { rsp: memories, ram, sure: true })
}

/// The processor takes no interrupt, whatever its pins and its timer do.
fn is_quiet(processor: &Vr4300) -> bool {
    let status = processor.system(STATUS);
    status & IE == 0 || status & EXL_ERL != 0 || status & IM == 0
}

/// Memories that nothing changes. Any other use of the bus is noted.
struct Still<'a> {
    /// DMEM and IMEM.
    rsp: Box<[u8; 0x2000]>,
    /// The main memory, or nothing while its chips are not in their places.
    ram: &'a [u8],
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
    fn read_line(&mut self, _: u64, address: u32, line: &mut [u32]) -> u32 {
        // Only the memory fills a line. A dirty one that it replaces is written back, and that is noted
        self.sure &= address < 0x0400_0000;
        let bytes = self.bytes(address, 4 * line.len());
        for (word, bytes) in line.iter_mut().zip(bytes.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*bytes);
        }
        if self.sure { ACCESS } else { NO_ANSWER }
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

/// **Whether an instruction gives something that depends on the time:** MFC0 and DMFC0 of Random, Count and Cause (which has the interrupts), and
/// TLBWR, which writes where Random says. The numbers are those of NEC's manual (chapters 5, 6 and 16). MTC0 and DMTC0 to Count, Compare and
/// Wired keep the time in the state, so it is not the same again. How long an instruction takes changes nothing else.
const fn uses_time(word: u32) -> bool {
    let (rs, rd) = (word >> 21 & 31, word >> 11 & 31);
    word >> 26 == 0x10
        && (matches!((rs, rd), (0 | 1, 1 | 9 | 13)) || rs >= 0x10 && word & 0x3F == 6)
}

/// **Whether the processor comes back to a state in which it was before,** with memories that nothing changes. All that decides what happens
/// next is the same then ([`Vr4300::goes_on_like`]), so it does the same for ever. Exceptions are part of such a loop, as they
/// are of the state. The state that is compared with moves on after 1, 2, 4 steps and so on, so that the way into the loop does not matter.
fn loops(mut processor: Vr4300, mut bus: Still<'_>) -> bool {
    let mut before = processor.clone();
    let mut moves_at = 1;
    // An instruction that needs more cycles looks the same before and after them. After an exception, it has to be fetched again
    let mut raised = false;
    for step in 1..=STEPS {
        // One instruction at most: a run ends after a cycle, and the first fetch after an exception takes one
        if processor.word().is_some_and(uses_time) {
            return false;
        }
        processor.run(&mut bus, processor.now() + 1);
        if !bus.sure || !is_quiet(&processor) {
            return false;
        }
        raised |= processor.word().is_none();
        let moved = raised || processor.instructions() != before.instructions();
        if moved && processor.goes_on_like(&before) {
            return true;
        }
        if step == moves_at {
            before.clone_from(&processor);
            (raised, moves_at) = (false, moves_at * 2);
        }
    }
    false
}

#[cfg(test)]
mod tests;
