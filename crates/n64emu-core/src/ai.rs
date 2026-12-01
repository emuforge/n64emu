//! The audio interface (AI): its two buffers, the samples that it plays, and how they become sound at a fixed rate.
//!
//! **Source:** n64brew's Audio Interface page. What is a guess is named.
//!
//! **Nothing here runs until something could tell.** Samples are read from the memory at their own times, so
//! the AI catches up before anything changes the memory that it still has to read ([`Ai::watched`]).

use forge_state::state_struct;

use crate::{
    time::{Edge, NEVER, Ratio, TICKS},
    timing::{SAMPLE_MORE, SHORTEST_SAMPLE},
};

/// How many samples a second the sound has, for each side.
pub const SOUND_RATE: u32 = 48_000;

/// A sample of the sound lasts this many quarters of a tick, which is a whole number: 15,625.
const STEP: u64 = TICKS * 4 / SOUND_RATE as u64;
const _: () = assert!(STEP * SOUND_RATE as u64 == TICKS * 4);

/// Makes sound at [`SOUND_RATE`] from samples that come at any rate.
///
/// **This is our choice, and not how the console's DAC sounds.** It goes in straight lines from one
/// sample to the next. That is simple, and loses some of the highest tones. All of it is in whole numbers: times are quarters
/// of a tick, and the place between two samples has 16 bits. So each machine makes the same samples, and no time
/// is lost. The line to a sample ends when the next one comes, so the sound is one sample late.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sound {
    /// The last two samples, and when the second one came.
    last: [[i16; 2]; 2],
    at: u64,
    /// When the next sample of the sound is, in quarters of a tick.
    next: u64,
}
state_struct!(Sound { last, at, next });

impl Sound {
    /// A sample comes, and all sound before it is made. Without `out`, only the time goes on.
    fn push(&mut self, at: u64, sample: [i16; 2], out: Option<&mut Vec<i16>>) {
        let (from, to) = (self.at * 4, at * 4);
        if let Some(out) = out {
            while self.next < to {
                let place = (self.next.saturating_sub(from) << 16) / (to - from).max(1);
                for side in 0..2 {
                    let [a, b] = [self.last[0][side], self.last[1][side]].map(i64::from);
                    out.push((a + ((b - a) * place as i64 >> 16)) as i16);
                }
                self.next += STEP;
            }
        } else if self.next < to {
            self.next += (to - self.next).div_ceil(STEP) * STEP;
        }
        self.last = [self.last[1], sample];
        self.at = at;
    }
}

/// Samples that are to be played.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Buffer {
    address: u32,
    left: u32,
}
state_struct!(Buffer { address, left });

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Ai {
    address: u32,
    enabled: bool,
    dac_rate: u32,
    bit_rate: u32,
    /// The one that is played, and the one after it.
    buffers: [Buffer; 2],
    count: u8,
    /// The first one has begun.
    begun: bool,
    /// The last buffer ended at a multiple of 8 KiB, so the next one is played from 8 KiB further on.
    carry: bool,
    /// The last 8 bytes that were read, and how many of their two samples are still to be played.
    read: [u8; 8],
    ready: u8,
    /// The next sample.
    edge: Edge,
    sound: Sound,
}
state_struct!(Ai {
    address,
    enabled,
    dac_rate,
    bit_rate,
    buffers,
    count,
    begun,
    carry,
    read,
    ready,
    edge,
    sound,
});

impl Ai {
    /// How many video clocks a sample has.
    fn period(&self) -> u64 {
        (u64::from(self.dac_rate) + SAMPLE_MORE).max(SHORTEST_SAMPLE)
    }

    /// Whether samples are read. **Guess:** none are while the clock for bits is off.
    fn plays(&self) -> bool {
        self.begun && self.enabled && self.bit_rate != 0
    }

    /// When it can next be seen to do something by itself: when the second buffer begins.
    pub(crate) fn next(&self, clock: Ratio) -> u64 {
        if self.count < 2 || !self.plays() {
            return NEVER;
        }
        let samples = u64::from(self.ready) + u64::from(self.buffers[0].left / 4);
        clock.after(self.edge, samples * self.period()).at
    }

    /// What it still has to read. Before anything there is changed, it has to catch up.
    pub(crate) fn watched(&self) -> std::ops::Range<u32> {
        let Buffer { address, left } = self.buffers[0];
        if self.plays() { address..address + left } else { 0..0 }
    }

    /// The first buffer begins, if it can. It says so, as that is an interrupt. **Guess:** it only begins while DMA is on.
    fn begin(&mut self) -> bool {
        let begins = self.count > 0 && !self.begun && self.enabled;
        if begins {
            if std::mem::take(&mut self.carry) {
                self.buffers[0].address = self.buffers[0].address.wrapping_add(0x2000) & 0xFF_FFF8;
            }
            self.begun = true;
        }
        begins
    }

    /// Plays all samples up to this time. `read` reads 8 bytes of the memory. It says whether a buffer began.
    ///
    /// **Guesses:** a buffer ends when its last sample was played, the left side is first, and there is silence when nothing is played.
    pub(crate) fn run_to(
        &mut self,
        time: u64,
        clock: Ratio,
        mut read: impl FnMut(u32, &mut [u8; 8]),
        mut out: Option<&mut Vec<i16>>,
    ) -> bool {
        let mut interrupt = false;
        while self.edge.at <= time {
            if self.ready == 0 && self.plays() {
                if self.buffers[0].left == 0 {
                    self.buffers = [self.buffers[1], Buffer::default()];
                    self.count -= 1;
                    self.begun = false;
                    interrupt |= self.begin();
                }
                if self.begun {
                    let buffer = &mut self.buffers[0];
                    read(buffer.address, &mut self.read);
                    buffer.address = (buffer.address + 8) & 0xFF_FFF8;
                    buffer.left -= 8;
                    self.carry = buffer.left == 0 && buffer.address & 0x1FFF == 0;
                    self.ready = 2;
                }
            }
            let mut sample = [0; 2];
            if self.ready > 0 {
                let at = usize::from(2 - self.ready) * 4;
                let [a, b, c, d] = [0, 1, 2, 3].map(|i| self.read[at + i]);
                sample = [i16::from_be_bytes([a, b]), i16::from_be_bytes([c, d])];
                self.ready -= 1;
            }
            self.sound.push(self.edge.at, sample, out.as_deref_mut());
            self.edge = clock.after(self.edge, self.period());
        }
        interrupt
    }

    /// Reads a register. It has caught up.
    pub(crate) fn read(&self, time: u64, register: u32, clock: Ratio) -> u32 {
        if register != 3 {
            // All others give the length
            return if self.count > 0 { self.buffers[0].left } else { 0 };
        }
        let full = u32::from(self.count == 2);
        // COUNT goes down from half of DACRATE, two times in each sample. **Guess:** where in a sample it is
        // when. The clock for bits (BC) is too fast to be read, as the page says, and is 0.
        let half = u64::from(self.dac_rate / 2);
        let (mut count, mut word) = (half, 0);
        if self.bit_rate != 0 {
            let passed = self.period().saturating_sub(clock.until(time, self.edge));
            count = half - (passed % (half + 1));
            word = u32::from(passed > half);
        }
        full << 31
            | u32::from(self.count > 0) << 30
            | u32::from(self.enabled) << 25
            | 1 << 24
            | 1 << 20
            | word << 19
            | (count as u32) << 1
            | full
    }

    /// Writes a register, but for AI_STATUS, which is the MI's. It has caught up, and says whether a buffer began.
    pub(crate) fn write(&mut self, register: u32, value: u32) -> bool {
        match register {
            0 => self.address = value & 0xFF_FFF8,
            1 => {
                // **Guesses:** a length of 0 is no buffer, and one that comes when both are used is lost
                let left = value & 0x3_FFF8;
                if left > 0 && self.count < 2 {
                    self.buffers[usize::from(self.count)] = Buffer { address: self.address, left };
                    self.count += 1;
                }
            }
            2 => self.enabled = value & 1 != 0,
            // **Guess:** the sample that is played now keeps its length
            4 => self.dac_rate = value & 0x3FFF,
            5 => self.bit_rate = value & 0xF,
            _ => {}
        }
        self.begin()
    }

    /// Whether it can be like this at this time.
    pub(crate) fn is_sane(&self, now: u64, clock: Ratio) -> bool {
        let count = usize::from(self.count);
        count <= 2
            && self.ready <= 2
            && (!self.begun || count > 0)
            && self.address & !0xFF_FFF8 == 0
            && self.dac_rate <= 0x3FFF
            && self.bit_rate <= 0xF
            && self.buffers.iter().all(|b| b.address & !0xFF_FFF8 == 0 && b.left & !0x3_FFF8 == 0)
            // Only one that has begun can have nothing left
            && self.buffers[..count].iter().skip(usize::from(self.begun)).all(|b| b.left > 0)
            && clock.has(self.edge)
            && self.edge.at > now
            && self.edge.at - now < TICKS
            && self.sound.at <= now
            && self.sound.next <= now * 4 + STEP
            && self.sound.next + STEP >= self.sound.at * 4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLOCK: Ratio = Ratio::new(1_071_000_000, 22);

    /// An AI that plays at about 44 kHz, with one buffer.
    fn playing(address: u32, length: u32) -> Ai {
        let mut ai = Ai::default();
        ai.write(4, 1103);
        ai.write(5, 15);
        ai.write(2, 1);
        ai.write(0, address);
        assert!(ai.write(1, length));
        ai
    }

    /// What the memory has: the place of each 16 bits.
    fn memory(address: u32, data: &mut [u8; 8]) {
        for (i, half) in (0u32..).zip(data.chunks_exact_mut(2)) {
            half.copy_from_slice(&((address / 2 + i) as u16).to_be_bytes());
        }
    }

    #[test]
    fn the_second_buffer_begins_with_an_interrupt_when_the_first_one_was_played() {
        let mut ai = playing(0x1000, 32);
        ai.write(0, 0x3000);
        assert!(!ai.write(1, 16));
        assert_eq!(ai.read(0, 3, CLOCK) >> 30, 3);
        let next = ai.next(CLOCK);
        assert_eq!(next, CLOCK.after(Edge::default(), 8 * 1104).at);
        assert!(!ai.run_to(next - 1, CLOCK, memory, None));
        assert!(ai.run_to(next, CLOCK, memory, None));
        // The first 8 bytes of it are read at once
        assert_eq!(ai.read(next, 1, CLOCK), 8);
        assert_eq!((ai.watched(), ai.next(CLOCK)), (0x3008..0x3010, NEVER));
        assert!(!ai.run_to(TICKS / 100, CLOCK, memory, None));
        assert_eq!(ai.read(TICKS / 100, 3, CLOCK) >> 30, 0);
    }

    #[test]
    fn a_third_buffer_is_lost() {
        let mut ai = playing(0x1000, 32);
        ai.write(1, 16);
        ai.write(1, 8);
        assert_eq!(ai.buffers.map(|b| b.left), [32, 16]);
    }

    #[test]
    fn a_buffer_that_ends_at_8_kib_moves_the_next_one() {
        for (address, moved) in [(0x1FF0, 0x2000), (0x1FE8, 0)] {
            let mut ai = playing(address, 16);
            ai.write(0, 0x5000);
            ai.write(1, 16);
            let next = ai.next(CLOCK);
            assert!(ai.run_to(next, CLOCK, memory, None));
            assert_eq!(ai.watched(), 0x5008 + moved..0x5010 + moved);
        }
        // Also when the next one comes later
        let mut ai = playing(0x1FF0, 16);
        ai.run_to(TICKS / 100, CLOCK, memory, None);
        ai.write(0, 0x5000);
        assert!(ai.write(1, 16));
        assert_eq!(ai.watched(), 0x7000..0x7010);
    }

    #[test]
    fn a_buffer_waits_until_dma_is_on() {
        let mut ai = Ai::default();
        ai.write(5, 15);
        assert!(!ai.write(1, 64));
        ai.run_to(TICKS / 100, CLOCK, memory, None);
        assert_eq!(ai.read(TICKS / 100, 1, CLOCK), 64);
        assert!(ai.write(2, 1));
    }

    #[test]
    fn a_second_of_any_rate_is_48000_samples_of_sound() {
        for rate in [0, 1103, 1519, 5000, 0x3FFF] {
            let mut ai = playing(0, 0x3_FFF8);
            ai.write(4, rate);
            let mut sound = Vec::new();
            // Ten seconds. A sample of the sound is made when the next one to play comes.
            ai.run_to(TICKS * 10, CLOCK, memory, Some(&mut sound));
            let made = sound.len() / 2;
            let late = (u64::from(rate) + 1) * u64::from(SOUND_RATE) / 48_000_000 + 2;
            assert!((480_000 - late as usize..=480_001).contains(&made), "{rate}: {made}");
        }
    }

    #[test]
    fn any_steps_and_frames_without_sound_leave_the_same() {
        let mut whole = playing(0x1000, 0x8000);
        whole.write(1, 0x4000);
        let mut pieces = whole.clone();
        let mut silent = whole.clone();
        let (mut all, mut parts, mut half) = (Vec::new(), Vec::new(), Vec::new());
        let end = TICKS / 4;
        whole.run_to(end, CLOCK, memory, Some(&mut all));
        let (mut time, mut step) = (0, 1);
        while time < end {
            time = (time + step).min(end);
            step = step * 7 % 100_003 + 1;
            pieces.run_to(time, CLOCK, memory, Some(&mut parts));
            let out = (time > end / 2).then_some(&mut half);
            silent.run_to(time, CLOCK, memory, out);
        }
        assert_eq!((&pieces, &silent), (&whole, &whole));
        assert_eq!(parts, all);
        assert!(!half.is_empty());
        assert_eq!(half[..], all[all.len() - half.len()..]);
    }

    #[test]
    fn sound_goes_in_straight_lines_between_the_samples() {
        let mut sound = Sound::default();
        let mut out = Vec::new();
        // One sample for each two of the sound, so each second one is half way
        let step = STEP / 2 * 4 / 4;
        for (n, value) in (1..).zip([0, 1000, -2000, 0, 0]) {
            sound.push(n * step, [value, 2 * value], Some(&mut out));
        }
        let left: Vec<i16> = out.iter().copied().step_by(2).collect();
        assert!(left.windows(2).any(|pair| pair[0] > 400 && pair[0] < 600 || pair[1] > 900));
        assert!(out.chunks(2).all(|pair| (pair[1] - 2 * pair[0]).abs() <= 1));
    }

    #[test]
    fn the_loudest_samples_stay_in_range() {
        let mut sound = Sound::default();
        let mut out = Vec::new();
        for n in 1..2000u64 {
            let value = if n % 2 == 0 { i16::MAX } else { i16::MIN };
            sound.push(n * 4111, [value, !value], Some(&mut out));
        }
        assert!(out.iter().any(|&s| s > 30_000) && out.iter().any(|&s| s < -30_000));
    }
}
