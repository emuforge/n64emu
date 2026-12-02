//! **Lockstep:** a block is run with a bus that records each call and its answer. Then a copy of the processor from before runs the same
//! number of the interpreter's steps, with a bus that gives the same answers. The calls and the whole state have to be the same.

use std::cell::Cell;

use n64_vr4300::{Bus, Size, Vr4300};

use crate::{Code, Jit};

/// A call to the bus, its answer, and the bus's stop and pins after it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Call {
    Read(u64, u32, Size, (u64, u32)),
    Write(u64, u32, Size, u64, u32),
    Masked(u64, u32, u64, u8, u32),
    ReadLine(u64, u32, Vec<u32>, u32),
    WriteLine(u64, u32, [u32; 4], u32),
    Failed(bool),
}

/// The bus, and what it was asked.
struct Recorder<'a, B> {
    bus: &'a mut B,
    log: Vec<(Call, u64, u8)>,
}

impl<B: Bus> Recorder<'_, B> {
    fn note(&mut self, call: Call) {
        let (stop, pins) = (self.bus.stop_at(), self.bus.interrupts());
        self.log.push((call, stop, pins));
    }
}

impl<B: Bus> Bus for Recorder<'_, B> {
    fn read(&mut self, at: u64, address: u32, size: Size) -> (u64, u32) {
        let answer = self.bus.read(at, address, size);
        self.note(Call::Read(at, address, size, answer));
        answer
    }
    fn write(&mut self, at: u64, address: u32, size: Size, value: u64) -> u32 {
        let answer = self.bus.write(at, address, size, value);
        self.note(Call::Write(at, address, size, value, answer));
        answer
    }
    fn write_masked(&mut self, at: u64, address: u32, value: u64, mask: u8) -> u32 {
        let answer = self.bus.write_masked(at, address, value, mask);
        self.note(Call::Masked(at, address, value, mask, answer));
        answer
    }
    fn read_line(&mut self, at: u64, address: u32, line: &mut [u32]) -> u32 {
        let answer = self.bus.read_line(at, address, line);
        self.note(Call::ReadLine(at, address, line.to_vec(), answer));
        answer
    }
    fn write_line(&mut self, at: u64, address: u32, line: &[u32; 4]) -> u32 {
        let answer = self.bus.write_line(at, address, line);
        self.note(Call::WriteLine(at, address, *line, answer));
        answer
    }
    fn stop_at(&self) -> u64 {
        self.bus.stop_at()
    }
    fn interrupts(&self) -> u8 {
        self.bus.interrupts()
    }
    fn failed(&mut self) -> bool {
        let failed = self.bus.failed();
        self.note(Call::Failed(failed));
        failed
    }
}

/// A bus that gives the recorded answers, and notes the first call that differs.
struct Replay<'a> {
    log: &'a [(Call, u64, u8)],
    at: usize,
    stop: u64,
    pins: u8,
    wrong: Cell<Option<String>>,
}

impl Replay<'_> {
    fn next(&mut self, call: &Call) -> Option<&Call> {
        let Some((recorded, stop, pins)) = self.log.get(self.at) else {
            self.wrong.set(Some(format!("an extra call {call:?}")));
            return None;
        };
        self.at += 1;
        (self.stop, self.pins) = (*stop, *pins);
        let same = match (recorded, call) {
            (Call::Read(a, b, c, _), Call::Read(x, y, z, _)) => (a, b, c) == (x, y, z),
            (Call::Write(a, b, c, d, _), Call::Write(x, y, z, w, _)) => {
                (a, b, c, d) == (x, y, z, w)
            }
            (Call::Masked(a, b, c, d, _), Call::Masked(x, y, z, w, _)) => {
                (a, b, c, d) == (x, y, z, w)
            }
            (Call::ReadLine(a, b, c, _), Call::ReadLine(x, y, z, _)) => {
                (a, b, c.len()) == (x, y, z.len())
            }
            (Call::WriteLine(a, b, c, _), Call::WriteLine(x, y, z, _)) => (a, b, c) == (x, y, z),
            (Call::Failed(_), Call::Failed(_)) => true,
            _ => false,
        };
        if !same && self.wrong.get_mut().is_none() {
            self.wrong.set(Some(format!("{call:?}, and the block made {recorded:?}")));
        }
        Some(recorded)
    }
}

impl Bus for Replay<'_> {
    fn read(&mut self, at: u64, address: u32, size: Size) -> (u64, u32) {
        match self.next(&Call::Read(at, address, size, (0, 0))) {
            Some(Call::Read(.., answer)) => *answer,
            _ => (0, n64_vr4300::NO_ANSWER),
        }
    }
    fn write(&mut self, at: u64, address: u32, size: Size, value: u64) -> u32 {
        match self.next(&Call::Write(at, address, size, value, 0)) {
            Some(Call::Write(.., answer)) => *answer,
            _ => 1,
        }
    }
    fn write_masked(&mut self, at: u64, address: u32, value: u64, mask: u8) -> u32 {
        match self.next(&Call::Masked(at, address, value, mask, 0)) {
            Some(Call::Masked(.., answer)) => *answer,
            _ => 1,
        }
    }
    fn read_line(&mut self, at: u64, address: u32, line: &mut [u32]) -> u32 {
        match self.next(&Call::ReadLine(at, address, line.to_vec(), 0)) {
            Some(Call::ReadLine(_, _, words, answer)) => {
                let answer = *answer;
                if words.len() == line.len() {
                    line.copy_from_slice(words);
                }
                answer
            }
            _ => n64_vr4300::NO_ANSWER,
        }
    }
    fn write_line(&mut self, at: u64, address: u32, line: &[u32; 4]) -> u32 {
        match self.next(&Call::WriteLine(at, address, *line, 0)) {
            Some(Call::WriteLine(.., answer)) => *answer,
            _ => 1,
        }
    }
    fn stop_at(&self) -> u64 {
        self.stop
    }
    fn interrupts(&self) -> u8 {
        self.pins
    }
    fn failed(&mut self) -> bool {
        matches!(self.next(&Call::Failed(false)), Some(Call::Failed(true)))
    }
}

/// Runs a block, and the interpreter from the same state, and panics with what differs. Never inlined: its copies of the processor would
/// make the caller's stack frame large, which costs a probe of each page on each call.
#[inline(never)]
#[cold]
pub(crate) fn run<B: Bus>(
    code: Code,
    start: u32,
    cpu: &mut Vr4300,
    bus: &mut B,
    words: &[u32],
    table: *const crate::compile::Chain,
) -> u32 {
    let length = words.len();
    let before = cpu.clone();
    let (stop, pins) = (bus.stop_at(), bus.interrupts());
    let mut recorder = Recorder { bus, log: Vec::new() };
    let mut ctx = crate::Ctx {
        cpu: std::ptr::from_mut(cpu),
        bus: std::ptr::from_mut(&mut recorder).cast(),
        step: crate::step::<Recorder<'_, B>>,
        advance: crate::advance::<Recorder<'_, B>>,
        begin: crate::begin,
        back: crate::back,
        table,
        next_code: 0,
        next_start: 0,
        next_block: 0,
        recheck: crate::recheck,
    };
    let end = Jit::call(code, start, &mut ctx);
    let steps = end - start;
    let log = recorder.log;
    let mut reference = before.clone();
    let mut replay = Replay { log: &log, at: 0, stop, pins, wrong: Cell::new(None) };
    for _ in 0..steps {
        reference.block_step(&mut replay);
    }
    let wrong = replay.wrong.take();
    let differences = reference.differences(cpu);
    if wrong.is_some() || replay.at != log.len() || !differences.is_empty() {
        eprintln!(
            "start {start} words {words:08X?}\ninterpreter from before:\n{}\nblock from before:\n{}",
            before.differences(&reference),
            before.differences(cpu)
        );
        panic!(
            "lockstep: a block of {length} instructions, entered at {:X}, made {steps} steps, from cycle {}.\ncalls: {wrong:?}, {} of {} made\n{differences}",
            before.pc(),
            before.now(),
            replay.at,
            log.len(),
        );
    }
    steps
}
