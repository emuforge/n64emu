//! The RDP's command interface (DPC): its registers, how commands are fetched, and how long they take.
//!
//! **Sources:** n64brew's Reality Display Processor/Interface page for the registers, and Appendix A of
//! US patent 6,331,856 for the commands that are looked at here. **How long commands take is a guess.** It only makes
//! time grow with the work, and is never how long a GPU takes.
//!
//! Commands are fetched into a buffer at their own times. **It is as if this ran all the time:** [`Dpc::run_to`] is called
//! before anything could tell, and before the memory is changed that a command could still be fetched from. Commands in
//! the RSP's data memory are copied when DPC_END is written. So what is written there later does not change them, which is
//! a guess. Programs that look at DPC_CURRENT first do not depend on it.

use std::cell::RefCell;

use forge_state::{StateIo, Stateful, state_struct};

use crate::{
    time::NEVER,
    timing::{COMMAND_BATCH, COMMAND_BUFFER, COMMAND_LINE, COMMAND_WORD, FILLED_DOTS, SYNC_FULL},
};

/// The most words that a command has.
const LONGEST: usize = 22;
/// The words of DMEM.
const DMEM: usize = 512;
const SYNC: u8 = 0x29;

/// Bits of DPC_STATUS.
const XBUS: u32 = 1;
const FREEZE: u32 = 2;
const FLUSH: u32 = 4;

/// **A write of a register never brings a full sync nearer than this many cycles after it,** unless it was already nearer. What a write
/// starts begins in the next cycle at the earliest, and a full sync is done [`SYNC_FULL`] cycles after its word ([`COMMAND_WORD`]).
/// So the RSP's writes of the registers can be seen this late at the earliest, by anything that does not access the console: a full sync's
/// interrupt is all that they bring about by themselves. A test checks it from random states.
// Only its test uses it: the slack that it was for is off, as Mario Kart 64 differed with it (not found why)
#[cfg(test)]
pub(crate) const SYNC_AFTER_WRITE: u64 = 1 + COMMAND_WORD + SYNC_FULL;

/// **How long the commands in the buffer take,** in sums from the first on, so that [`Dpc::next_sync`] need not work them out each time.
/// A command's time depends only on its words and on what the commands before it set, so it is the same until it starts:
/// [`Dpc::start_command`] takes it out then, and words that are fetched only come after it. **It is no state:** loading one forgets it,
/// and it is equal to any other.
///
/// Commands are numbered from the first one that was put in here. One has at least a word, so the buffer has at most
/// [`COMMAND_BUFFER`] of them.
#[derive(Clone, Debug)]
struct Timeline {
    /// For each command, at its number's place: its words.
    length: [u8; COMMAND_BUFFER],
    /// The cycles of all commands up to this one, from a start that only matters in differences.
    sum: [u64; COMMAND_BUFFER],
    /// Whether it is a full sync.
    sync: [bool; COMMAND_BUFFER],
    /// The number of the buffer's first command, and of the one after the last that is known.
    first: u64,
    end: u64,
    /// The cycles of all commands before the first.
    before: u64,
    /// The words of the known commands.
    words: usize,
    /// The first full sync among them.
    first_sync: Option<u64>,
    /// What is drawn to after the last of them.
    drawing: Drawing,
}

impl Default for Timeline {
    fn default() -> Self {
        Self {
            length: [0; COMMAND_BUFFER],
            sum: [0; COMMAND_BUFFER],
            sync: [false; COMMAND_BUFFER],
            first: 0,
            end: 0,
            before: 0,
            words: 0,
            first_sync: None,
            drawing: Drawing::default(),
        }
    }
}

/// A command's place in a [`Timeline`].
fn place(number: u64) -> usize {
    (number % COMMAND_BUFFER as u64) as usize
}

impl Timeline {
    /// The cycles of the commands from the first up to this one.
    fn through(&self, number: u64) -> u64 {
        self.sum[place(number)] - self.before
    }

    /// Adds the next command.
    fn push(&mut self, length: usize, cycles: u64, sync: bool) {
        let at = place(self.end);
        let before =
            if self.end == self.first { self.before } else { self.sum[place(self.end - 1)] };
        (self.length[at], self.sum[at], self.sync[at]) = (length as u8, before + cycles, sync);
        if sync && self.first_sync.is_none() {
            self.first_sync = Some(self.end);
        }
        self.words += length;
        self.end += 1;
    }

    /// The first command started.
    fn pop(&mut self, length: usize, cycles: u64) {
        if self.first == self.end {
            return;
        }
        let at = place(self.first);
        debug_assert_eq!(
            (usize::from(self.length[at]), self.through(self.first)),
            (length, cycles),
            "the timeline is not that of the buffer"
        );
        self.before = self.sum[at];
        self.words -= length;
        self.first += 1;
        if self.first_sync == Some(self.first - 1) {
            self.first_sync = (self.first..self.end).find(|&number| self.sync[place(number)]);
        }
    }
}

/// The [`Timeline`] behind a [`RefCell`], as finding the next full sync does not change the interface.
#[derive(Clone, Debug, Default)]
struct Known(RefCell<Option<Box<Timeline>>>);

impl PartialEq for Known {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Known {}

/// When the registers last could have changed. **It is no state:** after one is loaded it is not known, which is as if it were always just now.
#[derive(Clone, Copy, Debug)]
struct Changed {
    /// DPC_START, DPC_END and DPC_CURRENT: at a write or a fetch.
    addresses: u64,
    /// DPC_STATUS: at a write or any step.
    status: u64,
}

impl Default for Changed {
    fn default() -> Self {
        Self { addresses: NEVER, status: NEVER }
    }
}

impl PartialEq for Changed {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Changed {}

/// What [`Dpc::run_to`] needs of the console.
pub(crate) trait Fetch {
    /// How many words a command has that starts with this one.
    fn length(first: u64) -> usize;
    /// Reads words from RDRAM, and says when they are there.
    fn fetch(&mut self, at: u64, address: u32, words: &mut [u64]) -> u64;
    /// A command starts.
    fn start(&mut self, at: u64, words: &[u64]);
    /// A full sync is done.
    fn synced(&mut self);
}

/// A counter of cycles in which something was busy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Busy {
    /// All cycles up to `until`, which can be in the future, as what was started will end then.
    count: u64,
    until: u64,
}
state_struct!(Busy { count, until });

impl Busy {
    fn start(&mut self, at: u64, cycles: u64) {
        self.count += cycles;
        self.until = at + cycles;
    }

    fn read(&self, now: u64) -> u32 {
        (self.count.wrapping_sub(self.until.saturating_sub(now)) & 0xFF_FFFF) as u32
    }

    fn clear(&mut self, now: u64) {
        self.count = self.until.saturating_sub(now);
    }
}

/// What is drawn to, and how. Both only change how long commands take.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Drawing {
    /// 0: one cycle for each dot, 1: two, 2: copy, 3: fill.
    cycle_type: u8,
    /// The scissor box: left, top, right and bottom, in quarters of a dot.
    scissor: [u16; 4],
}
state_struct!(Drawing { cycle_type, scissor });

/// Takes bits out of a command's word.
fn bits(word: u64, low: u32, count: u32) -> i64 {
    (word >> low & ((1 << count) - 1)) as i64
}

/// The same, with a sign.
fn signed(word: u64, low: u32, count: u32) -> i64 {
    bits(word, low, count) << (64 - count) >> (64 - count)
}

impl Drawing {
    fn size(&self) -> [i64; 2] {
        let [left, top, right, bottom] = self.scissor.map(i64::from);
        [right - left, bottom - top].map(|size| size.max(0))
    }

    /// How long a number of dots takes, in this many lines. Both are in 16ths, as each side is in quarters.
    fn dots(&self, dots: i64, lines: i64) -> u64 {
        let dots = (dots.max(0) as u64).div_ceil(16);
        let time = match self.cycle_type {
            0 => dots,
            1 => dots * 2,
            _ => dots.div_ceil(FILLED_DOTS),
        };
        time + COMMAND_LINE * (lines.max(0) as u64).div_ceil(4)
    }

    /// A rectangle, cut off at the scissor box. Which corner comes first does not matter here.
    fn rectangle(&self, word: u64) -> u64 {
        let side = |a: i64, b: i64, low: u16, high: u16| {
            (a.max(b).min(high.into()) - a.min(b).max(low.into())).max(0)
        };
        let [left, top, right, bottom] = self.scissor;
        let width = side(bits(word, 44, 12), bits(word, 12, 12), left, right);
        let height = side(bits(word, 32, 12), bits(word, 0, 12), top, bottom);
        // In these two, the last row and column are drawn too
        let more = if self.cycle_type >= 2 && width * height > 0 { 4 } else { 0 };
        self.dots((width + more) * (height + more), height + more)
    }

    /// About how many dots a triangle has: its width at three heights. It is not cut off exactly, but is at most as
    /// large as the scissor box.
    fn triangle(&self, words: &[u64]) -> u64 {
        let &[y, low, high, middle, ..] = words else { return 0 };
        let [y_low, y_middle, y_high] = [32, 16, 0].map(|bit| signed(y, bit, 14));
        // Coordinates have 16 bits of fraction, and slopes are for a line, so for 4 steps of y
        let edge = |word: u64| (signed(word, 32, 32), signed(word, 0, 32));
        let at = |(x, slope): (i64, i64), steps: i64| x + slope * steps / 4;
        let [size_x, size_y] = self.size();
        let width = |a: i64, b: i64| ((a - b).abs() >> 14).min(size_x);
        let top = (y_middle - y_high).max(0);
        let bottom = (y_low - y_middle.max(y_high)).max(0);
        let (major, upper, lower) = (edge(high), edge(middle), edge(low));
        let dots = (width(upper.0, major.0) + width(at(upper, top), at(major, top))) * top
            + (width(lower.0, at(major, top)) + width(at(lower, bottom), at(major, top + bottom)))
                * bottom;
        self.dots((dots / 2).min(size_x * size_y), (top + bottom).min(size_y))
    }

    /// How long a command takes, and how much of it is loading texture memory. It also takes what it sets.
    fn time(&mut self, words: &[u64]) -> (u64, u64) {
        let first = words[0];
        let own = words.len() as u64 * COMMAND_WORD;
        // Loads are counted as 16 bits for each texel, as the sizes of the textures are not kept here
        let load = |texels: i64| (texels.max(0) as u64).div_ceil(4);
        let loaded = match bits(first, 56, 6) {
            0x30 => load(bits(first, 14, 10) - bits(first, 46, 10) + 1),
            0x33 => load(bits(first, 12, 12) - bits(first, 44, 12) + 1),
            0x34 => {
                let width = bits(first, 14, 10) - bits(first, 46, 10) + 1;
                let height = bits(first, 2, 10) - bits(first, 34, 10) + 1;
                load(width.max(0)) * height.max(0) as u64
            }
            _ => 0,
        };
        let drawn = match bits(first, 56, 6) {
            0x08..=0x0F => self.triangle(words),
            0x24 | 0x25 | 0x36 => self.rectangle(first),
            0x29 => SYNC_FULL,
            0x2D => {
                self.scissor = [44, 32, 12, 0].map(|bit| bits(first, bit, 12) as u16);
                0
            }
            0x2F => {
                self.cycle_type = bits(first, 52, 2) as u8;
                0
            }
            _ => 0,
        };
        (own + loaded + drawn, loaded)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Dpc {
    start: u32,
    end: u32,
    start_pending: bool,
    end_pending: bool,
    /// XBUS, FREEZE and FLUSH.
    modes: u32,
    /// The transfer: where it is, and where it ends.
    current: u32,
    stop: u32,
    /// When the next fetch can start: the last one has arrived, there is room, and there is something to fetch.
    fetch_from: u64,

    /// The buffer, from the oldest word on.
    buffer: [u64; COMMAND_BUFFER],
    first: usize,
    count: usize,
    /// How many of the words came last, and when they are there.
    fresh: usize,
    arrival: u64,

    /// When the last command that started is done, and commands can start again after FREEZE.
    done: u64,
    thawed: u64,
    /// The last command that started is a full sync, and it is not done.
    syncing: bool,
    drawing: Drawing,

    clock_from: u64,
    commands: Busy,
    loads: Busy,
    /// How long the pipeline was busy before the last time, and since when it is now.
    pipe: u64,
    pipe_since: Option<u64>,

    /// What DMEM had where commands are, when they were given.
    dmem: Box<[u64; DMEM]>,
    /// When [`Dpc::run_to`] next has something to do. It follows from the rest.
    next: u64,
    timeline: Known,
    changed: Changed,
}

impl Default for Dpc {
    fn default() -> Self {
        Self {
            start: 0,
            end: 0,
            start_pending: false,
            end_pending: false,
            modes: 0,
            current: 0,
            stop: 0,
            fetch_from: 0,
            buffer: [0; COMMAND_BUFFER],
            first: 0,
            count: 0,
            fresh: 0,
            arrival: 0,
            done: 0,
            thawed: 0,
            syncing: false,
            drawing: Drawing::default(),
            clock_from: 0,
            commands: Busy::default(),
            loads: Busy::default(),
            pipe: 0,
            pipe_since: None,
            dmem: vec![0; DMEM].into_boxed_slice().try_into().unwrap(),
            next: NEVER,
            timeline: Known::default(),
            changed: Changed::default(),
        }
    }
}

impl Stateful for Dpc {
    fn state(&mut self, io: &mut StateIo) {
        let Self {
            start,
            end,
            start_pending,
            end_pending,
            modes,
            current,
            stop,
            fetch_from,
            buffer,
            first,
            count,
            fresh,
            arrival,
            done,
            thawed,
            syncing,
            drawing,
            clock_from,
            commands,
            loads,
            pipe,
            pipe_since,
            dmem,
            next: _,
            timeline,
            changed,
        } = self;
        *timeline = Known::default();
        *changed = Changed::default();
        start.state(io);
        end.state(io);
        start_pending.state(io);
        end_pending.state(io);
        modes.state(io);
        current.state(io);
        stop.state(io);
        fetch_from.state(io);
        buffer.state(io);
        first.state(io);
        count.state(io);
        fresh.state(io);
        arrival.state(io);
        done.state(io);
        thawed.state(io);
        syncing.state(io);
        drawing.state(io);
        clock_from.state(io);
        commands.state(io);
        loads.state(io);
        pipe.state(io);
        pipe_since.state(io);
        dmem.state(io);
    }
}

/// What happens next.
enum Step {
    Synced,
    Start(usize),
    Fetch,
}

impl Dpc {
    pub(crate) fn is_frozen(&self) -> bool {
        self.frozen()
    }

    /// Estimates RDP execution cycles for an HLE-emitted command stream using the same [`Drawing`]
    /// model as [`Dpc`], keeping scissor and cycle-type state in sync with the stream.
    pub(crate) fn estimate_hle_cycles(&mut self, words: &[u64], lens: &[u8]) -> u64 {
        let mut total = 0u64;
        let mut off = 0usize;
        for &len in lens {
            let n = usize::from(len);
            if let Some(cmd) = words.get(off..off + n)
                && !cmd.is_empty()
            {
                total = total.saturating_add(self.drawing.time(cmd).0);
            }
            off += n;
        }
        total
    }

    fn frozen(&self) -> bool {
        self.modes & FREEZE != 0
    }

    /// The transfer has something left. **Guess:** it has nothing when its end is before where it is.
    fn fetching(&self) -> bool {
        self.current < self.stop
    }

    fn word(&self, at: usize) -> u64 {
        self.buffer[(self.first + at) % COMMAND_BUFFER]
    }

    /// The length of the command at a place in the buffer, if all of it is there, and when it can start.
    fn command<F: Fetch>(&self, at: usize, done: u64) -> Option<(usize, u64)> {
        let left = self.count.checked_sub(at).filter(|&left| left > 0)?;
        let length = F::length(self.word(at)).clamp(1, LONGEST);
        let fresh = at + length > self.count - self.fresh;
        (length <= left).then(|| {
            let arrived = if fresh { self.arrival } else { 0 };
            (length, done.max(self.thawed).max(arrived))
        })
    }

    fn step<F: Fetch>(&self) -> Option<(u64, Step)> {
        if self.syncing {
            // **Guess:** what comes after a full sync waits for it, and is still fetched
            let fetch = self.fetch_time().filter(|&at| at < self.done);
            return Some(match fetch {
                Some(at) => (at, Step::Fetch),
                None => (self.done, Step::Synced),
            });
        }
        let start = if self.frozen() { None } else { self.command::<F>(0, self.done) };
        match (start, self.fetch_time()) {
            (Some((length, at)), fetch) if fetch.is_none_or(|fetch| at <= fetch) => {
                Some((at, Step::Start(length)))
            }
            (_, Some(at)) => Some((at, Step::Fetch)),
            (Some(_) | None, None) => None,
        }
    }

    /// When the next words are fetched, if there are any and there is room.
    fn fetch_time(&self) -> Option<u64> {
        let room = COMMAND_BUFFER - self.count >= COMMAND_BATCH;
        (self.fetching() && room && !self.frozen()).then(|| self.fetch_from.max(self.arrival))
    }

    /// When [`Dpc::run_to`] has something to do. Nobody has to call it before that.
    pub(crate) fn next(&self) -> u64 {
        self.next
    }

    /// Finds [`Dpc::next`]. It is needed after a state was loaded, and is done by all others.
    pub(crate) fn find_next<F: Fetch>(&mut self) {
        self.next = self.step::<F>().map_or(NEVER, |(at, _)| at);
    }

    /// **When a full sync could be done next.** It is not before all commands in the buffer are, if none of them is
    /// one, as what is fetched later comes after them.
    #[inline(never)]
    pub(crate) fn next_sync<F: Fetch>(&self) -> u64 {
        // With a batch or less, most words have just come, and going through them costs less than the timeline does
        if self.count <= COMMAND_BATCH {
            return self.sync_by_commands::<F>();
        }
        let sync = self.sync_by_timeline::<F>();
        debug_assert_eq!(
            sync,
            self.sync_by_commands::<F>(),
            "the timeline gives another full sync"
        );
        sync
    }

    /// [`Dpc::next_sync`] by the [`Timeline`]. After the first command, one starts when the one before it is done, which is after
    /// `thawed` too, so that the sums are the times, but for the commands that have words that came last and wait for them.
    #[inline(never)]
    fn sync_by_timeline<F: Fetch>(&self) -> u64 {
        if self.syncing {
            return self.done;
        }
        let Some((next, _)) = self.step::<F>() else { return NEVER };
        if self.frozen() {
            return NEVER;
        }
        let mut known = self.timeline.0.borrow_mut();
        let timeline = &mut **known.get_or_insert_with(Box::default);
        if timeline.first == timeline.end {
            (timeline.words, timeline.drawing) = (0, self.drawing);
        }
        // The commands that are all there now
        let mut words = [0; LONGEST];
        while let Some((length, _)) = self.command::<F>(timeline.words, 0) {
            let words = &mut words[..length];
            for (word, place) in words.iter_mut().zip(timeline.words..) {
                *word = self.word(place);
            }
            let cycles = timeline.drawing.time(words).0;
            timeline.push(length, cycles, bits(words[0], 56, 6) == i64::from(SYNC));
        }
        let last = timeline.first_sync.unwrap_or(timeline.end);
        // The first command with words that came last, and where it begins
        let (mut fresh, mut at) = (timeline.end, timeline.words);
        while fresh > timeline.first {
            let length = usize::from(timeline.length[place(fresh - 1)]);
            if at > self.count - self.fresh {
                (fresh, at) = (fresh - 1, at - length);
            } else {
                break;
            }
        }
        let mut done = if fresh == timeline.first {
            self.done
        } else {
            self.done.max(self.thawed) + timeline.through(fresh.min(last + 1) - 1)
        };
        let mut number = fresh;
        while number < timeline.end.min(last + 1) {
            let (length, start) =
                self.command::<F>(at, done).expect("a command that is known is there");
            done = start + timeline.through(number)
                - if number == timeline.first { 0 } else { timeline.through(number - 1) };
            (number, at) = (number + 1, at + length);
        }
        if timeline.first_sync.is_some() {
            return done;
        }
        if self.fetching() { next.max(done) } else { NEVER }
    }

    /// The same, by going through all commands in the buffer. It is what the timeline is checked with.
    fn sync_by_commands<F: Fetch>(&self) -> u64 {
        if self.syncing {
            return self.done;
        }
        let Some((next, _)) = self.step::<F>() else { return NEVER };
        if self.frozen() {
            return NEVER;
        }
        let (mut at, mut done, mut drawing) = (0, self.done, self.drawing);
        let mut words = [0; LONGEST];
        while let Some((length, start)) = self.command::<F>(at, done) {
            let words = &mut words[..length];
            for (word, place) in words.iter_mut().zip(at..) {
                *word = self.word(place);
            }
            done = start + drawing.time(words).0;
            if bits(words[0], 56, 6) == i64::from(SYNC) {
                return done;
            }
            at += length;
        }
        if self.fetching() { next.max(done) } else { NEVER }
    }

    /// Does all that happens up to this time.
    #[inline(never)]
    pub(crate) fn run_to<F: Fetch>(&mut self, time: u64, bus: &mut F) {
        while self.next <= time {
            let Some((at, step)) = self.step::<F>() else { break };
            self.changed.status = at;
            match step {
                Step::Synced => {
                    self.syncing = false;
                    if let Some(since) = self.pipe_since.take() {
                        self.pipe += at - since;
                    }
                    bus.synced();
                }
                Step::Start(length) => self.start_command(at, length, bus),
                Step::Fetch => self.fetch(at, bus),
            }
            self.find_next::<F>();
        }
    }

    fn start_command<F: Fetch>(&mut self, at: u64, length: usize, bus: &mut F) {
        let mut words = [0; LONGEST];
        let words = &mut words[..length];
        for (word, place) in words.iter_mut().zip(0..) {
            *word = self.word(place);
        }
        let (cycles, loading) = self.drawing.time(words);
        if let Some(timeline) = self.timeline.0.get_mut() {
            timeline.pop(length, cycles);
        }
        let room = COMMAND_BUFFER - self.count >= COMMAND_BATCH;
        self.first = (self.first + length) % COMMAND_BUFFER;
        self.count -= length;
        self.fresh = self.fresh.min(self.count);
        if !room {
            self.fetch_from = self.fetch_from.max(at);
        }
        self.done = at + cycles;
        self.commands.start(at, cycles);
        self.pipe_since.get_or_insert(at);
        if loading > 0 {
            self.loads.start(at, cycles);
        }
        self.syncing = bits(words[0], 56, 6) == i64::from(SYNC);
        bus.start(at, words);
    }

    fn fetch<F: Fetch>(&mut self, at: u64, bus: &mut F) {
        self.changed.addresses = at;
        let left = ((self.stop - self.current) / 8) as usize;
        let mut words = [0; COMMAND_BATCH];
        let words = &mut words[..left.min(COMMAND_BATCH)];
        self.arrival = if self.modes & XBUS == 0 {
            bus.fetch(at, self.current, words)
        } else {
            for (word, place) in words.iter_mut().zip((self.current / 8) as usize..) {
                *word = self.dmem[place % DMEM];
            }
            // **Guess:** the bus from DMEM moves 8 bytes in a cycle
            at + words.len() as u64
        };
        for &word in &*words {
            self.buffer[(self.first + self.count) % COMMAND_BUFFER] = word;
            self.count += 1;
        }
        self.fresh = words.len();
        self.current += words.len() as u32 * 8;
        self.pipe_since.get_or_insert(at);
        self.begin_pending(at);
    }

    /// The transfer that waits begins, if it can.
    fn begin_pending(&mut self, at: u64) {
        if self.end_pending && !self.fetching() && self.modes & (FREEZE | FLUSH) == 0 {
            (self.current, self.stop) = (self.start, self.end);
            (self.start_pending, self.end_pending) = (false, false);
            self.fetch_from = self.fetch_from.max(at);
        }
    }

    /// Copies what DMEM has for a transfer.
    fn copy(&mut self, from: u32, to: u32, dmem: &[u8; 4096]) {
        for at in (from / 8..to / 8).take(DMEM) {
            let place = at as usize % DMEM;
            let word = dmem.as_chunks::<8>().0[place];
            self.dmem[place] = u64::from_be_bytes(word);
        }
    }

    /// Whether a write of this register takes anything from DMEM: DPC_END while XBUS is set, and DPC_STATUS when it sets XBUS
    /// ([`Dpc::write`]). Otherwise `dmem` is not looked at.
    pub(crate) fn takes_dmem(&self, register: u8, value: u32) -> bool {
        match register & 7 {
            1 => self.modes & XBUS != 0,
            3 => value & 3 == 2 && self.modes & XBUS == 0,
            _ => false,
        }
    }

    /// Reads a register. It has been run up to now.
    pub(crate) fn read(&self, now: u64, register: u8) -> u32 {
        match register & 7 {
            0 => self.start,
            1 => self.end,
            2 => self.current,
            3 => {
                let commands = self.count > 0 || self.done > now;
                let pipe = self.pipe_since.is_some();
                let loads = self.loads.until > now;
                let room = COMMAND_BUFFER - self.count >= COMMAND_BATCH;
                // **Guesses:** DMA_BUSY is a transfer that has something left, CBUF_READY is room in the buffer, and GCLK
                // is the same as PIPE_BUSY, as no waits for the memory are known here
                self.modes
                    | u32::from(pipe) << 3
                    | u32::from(loads) << 4
                    | u32::from(pipe) << 5
                    | u32::from(commands) << 6
                    | u32::from(room) << 7
                    | u32::from(self.fetching()) << 8
                    | u32::from(self.end_pending) << 9
                    | u32::from(self.start_pending) << 10
            }
            4 => (now.wrapping_sub(self.clock_from) & 0xFF_FFFF) as u32,
            5 => self.commands.read(now),
            6 => {
                let running = self.pipe_since.map_or(0, |since| now - since);
                ((self.pipe + running) & 0xFF_FFFF) as u32
            }
            _ => self.loads.read(now),
        }
    }

    /// Writes a register. It has been run up to now. What this starts happens in the next cycle at the earliest, so
    /// that it comes after everything that happens now.
    pub(crate) fn write<F: Fetch>(
        &mut self,
        now: u64,
        register: u8,
        value: u32,
        dmem: &[u8; 4096],
    ) {
        let next = now + 1;
        self.changed = Changed { addresses: now, status: now };
        match register & 7 {
            0 => {
                self.start = value & 0xFF_FFF8;
                self.start_pending = true;
            }
            1 => {
                let before = if self.start_pending { self.start } else { self.stop };
                // While a transfer waits, all of it is copied again
                self.end = value & 0xFF_FFF8;
                if self.modes & XBUS != 0 {
                    self.copy(before, self.end, dmem);
                }
                if self.start_pending {
                    self.end_pending = true;
                    self.begin_pending(next);
                } else if self.modes & FLUSH == 0 {
                    self.stop = self.end;
                    self.fetch_from = self.fetch_from.max(next);
                }
            }
            3 => self.write_status(now, value, dmem),
            _ => {}
        }
        self.find_next::<F>();
    }

    fn write_status(&mut self, now: u64, value: u32, dmem: &[u8; 4096]) {
        let before = self.modes;
        for bit in 0..3 {
            // **Guess:** as in the MI, setting and clearing at the same time changes nothing
            match value >> (bit * 2) & 3 {
                1 => self.modes &= !(1 << bit),
                2 => self.modes |= 1 << bit,
                _ => {}
            }
        }
        let (set, cleared) = (self.modes & !before, before & !self.modes);
        if set & XBUS != 0 {
            *self.dmem = std::array::from_fn(|at| u64::from_be_bytes(dmem.as_chunks::<8>().0[at]));
        }
        if self.modes & FLUSH != 0 {
            // **Guess:** what waits is gone too, and what is in the buffer is not
            self.stop = self.current;
            (self.start_pending, self.end_pending) = (false, false);
        }
        if cleared & (FREEZE | FLUSH) != 0 {
            // **Guess:** a command that had started went on while it was frozen
            if cleared & FREEZE != 0 {
                self.thawed = now + 1;
            }
            self.fetch_from = self.fetch_from.max(now + 1);
            self.begin_pending(now + 1);
        }
        if value & 1 << 6 != 0 {
            self.loads.clear(now);
        }
        if value & 1 << 7 != 0 {
            self.pipe = 0;
            if let Some(since) = &mut self.pipe_since {
                *since = now;
            }
        }
        if value & 1 << 8 != 0 {
            self.commands.clear(now);
        }
        if value & 1 << 9 != 0 {
            self.clock_from = now;
        }
    }

    /// **The first time after `now` at which one of these registers could read otherwise than at `now`,** if nothing but the
    /// interface's own steps happens: bit `n` of `registers` is register `n`. It has been run up to `now`. [`NEVER`] is never.
    /// **It can be too early, and never too late.** It is for the RSP's loops that wait on the registers (`n64_rsp::Bus::dpc_steady_until`).
    ///
    /// - DPC_START and DPC_END only change by writes.
    /// - DPC_CURRENT only moves at a fetch, and a transfer that waits begins at one too ([`Dpc::begin_pending`]). Without a transfer that
    ///   has something left, or while frozen, there is none until a write. With room in the buffer, it is at [`Dpc::fetch_time`] or later, as a
    ///   command that starts never moves a fetch earlier. Without room, it is the next step at the earliest.
    /// - DPC_STATUS changes at a step ([`Dpc::next`]), when the last command is done, and when a load ends. Nothing else of it moves by itself.
    /// - **DPC_CLOCK counts each cycle, always,** and the other three counters each cycle while what they count is busy. Then it is the next cycle.
    ///   Otherwise they only begin to count at a step.
    pub(crate) fn steady_until(&self, now: u64, registers: u8) -> u64 {
        let step = self.next.max(now + 1);
        let mut until = NEVER;
        let mut each = |register: u8, at: u64| {
            if registers >> register & 1 != 0 {
                until = until.min(at);
            }
        };
        let fetch = match (self.fetching() && !self.frozen(), self.fetch_time()) {
            (false, _) => NEVER,
            (true, Some(at)) => at.max(step),
            (true, None) => step,
        };
        each(2, fetch);
        let mut status = step;
        for end in [self.done, self.loads.until] {
            if end > now {
                status = status.min(end);
            }
        }
        each(3, status);
        each(4, now + 1);
        each(5, if self.commands.until > now { now + 1 } else { step });
        each(6, if self.pipe_since.is_some() { now + 1 } else { step });
        each(7, if self.loads.until > now { now + 1 } else { step });
        until
    }

    /// **Whether one of these registers could have read otherwise at `at` than it does now,** or in between. `at` is not after `now`. It can be true too often,
    /// and is never wrongly false. At the same cycle, the RSP reads before anything else happens.
    pub(crate) fn changed_after(&self, at: u64, now: u64, registers: u8) -> bool {
        let ended = |end: u64| (at..=now).contains(&end);
        at != now
            && (registers & 0b0111 != 0 && self.changed.addresses >= at
                || registers & 0b1000 != 0
                    && (self.changed.status >= at || ended(self.done) || ended(self.loads.until))
                || registers & 0b1111_0000 != 0)
    }

    /// Reads all 8 DPC registers and computes each register's `steady_until` time in a single pass,
    /// avoiding 8 separate `read` + `steady_until` calls when constructing `Rcp::ahead`.
    #[inline]
    pub(crate) fn ahead(&self, now: u64) -> ([u32; 8], [u64; 8]) {
        let fetching = self.fetching();
        let commands_busy = self.count > 0 || self.done > now;
        let pipe_busy = self.pipe_since.is_some();
        let loads_busy = self.loads.until > now;
        let room = COMMAND_BUFFER - self.count >= COMMAND_BATCH;
        let status_reg = self.modes
            | u32::from(pipe_busy) << 3
            | u32::from(loads_busy) << 4
            | u32::from(pipe_busy) << 5
            | u32::from(commands_busy) << 6
            | u32::from(room) << 7
            | u32::from(fetching) << 8
            | u32::from(self.end_pending) << 9
            | u32::from(self.start_pending) << 10;
        let running = self.pipe_since.map_or(0, |since| now - since);
        let values = [
            self.start,
            self.end,
            self.current,
            status_reg,
            (now.wrapping_sub(self.clock_from) & 0xFF_FFFF) as u32,
            self.commands.read(now),
            ((self.pipe + running) & 0xFF_FFFF) as u32,
            self.loads.read(now),
        ];

        let step = self.next.max(now + 1);
        let fetch = if !fetching || self.frozen() {
            NEVER
        } else if room {
            self.fetch_from.max(self.arrival).max(step)
        } else {
            step
        };
        let mut status_steady = step;
        if self.done > now {
            status_steady = status_steady.min(self.done);
        }
        if self.loads.until > now {
            status_steady = status_steady.min(self.loads.until);
        }
        let steady = [
            NEVER,
            NEVER,
            fetch,
            status_steady,
            now + 1,
            if self.commands.until > now { now + 1 } else { step },
            if pipe_busy { now + 1 } else { step },
            if loads_busy { now + 1 } else { step },
        ];
        (values, steady)
    }

    /// The RDP is drawing or loading.
    pub(crate) fn busy(&self, now: u64) -> bool {
        self.done > now
    }

    /// Whether it can be like this at this time, after it was run up to then.
    pub(crate) fn is_sane(&self, now: u64) -> bool {
        // A command draws at most a whole box of 1024 by 1024 dots, with two cycles for each of them
        let last = now + (1 << 32);
        [self.start, self.end, self.current, self.stop].iter().all(|a| a & !0xFF_FFF8 == 0)
            && self.modes & !(XBUS | FREEZE | FLUSH) == 0
            && self.first < COMMAND_BUFFER
            && self.count <= COMMAND_BUFFER
            && self.fresh <= self.count.min(COMMAND_BATCH)
            && [self.fetch_from, self.arrival, self.done, self.thawed].iter().all(|&at| at <= last)
            && (!self.syncing || self.done > now)
            && self.drawing.cycle_type < 4
            && self.drawing.scissor.iter().all(|&side| side < 0x1000)
            && self.clock_from <= now
            && [self.commands, self.loads].iter().all(|b| b.until <= last && b.count <= last)
            && self.pipe <= now
            // A fetch that a write just started comes one cycle later
            && self.pipe_since.is_none_or(|since| since <= now)
    }
}

#[cfg(test)]
mod tests;
