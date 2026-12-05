//! The main memory, with the commands of the RDP that could use it.
//!
//! **The emulated RDP and the GPU are two things.** A command starts at a time that only the console's model
//! decides. From then on, what it does to the memory can be seen (a guess, as when each dot is written is not known). The GPU does
//! it whenever it can. So **before anybody reads what it could still write, or writes what it could still use, it has to finish.**
//! Every access to the memory goes through here, so that this cannot be forgotten.

use std::ops::Range;

use forge_state::{StateIo, Stateful};

use crate::{
    parts::Rdp,
    rdram::{CHIP, Channel, Chips, NO_CHIP, OVER, Ri},
};

/// How many words are kept before the RDP gets them.
const KEPT: usize = 1024;

/// The chips, the RI, and who uses the memory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Bank {
    pub(crate) chips: Chips,
    pub(crate) ri: Ri,
    pub(crate) channel: Channel,
}

impl Bank {
    pub(crate) fn new(size: u32) -> Self {
        Self { chips: Chips::new(size), ri: Ri::new(), channel: Channel::default() }
    }
}

impl Stateful for Bank {
    fn state(&mut self, io: &mut StateIo) {
        self.chips.state(io);
        self.ri.state(io);
        self.channel.state(io);
    }
}

fn overlaps(all: &[Range<u32>], range: &Range<u32>) -> bool {
    all.iter().any(|other| other.start < range.end && range.start < other.end)
}

/// **For developers:** who uses the memory, for counting why the RDP had to finish. It changes nothing else.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum User {
    /// The processor, or the core's own reads of RDRAM.
    #[default]
    Processor,
    /// The RSP's DMA.
    RspDma,
    /// The PI's DMA.
    PiDma,
    /// The SI's DMA.
    SiDma,
    /// The AI's reads of samples.
    Sound,
    /// The RDP's command interface, fetching commands.
    Fetch,
    /// The VI's picture.
    Picture,
    /// A state, or the memory for tools.
    State,
}

/// How many users there are.
pub const USERS: usize = 8;

/// **For developers:** how the core used the RDP since the console was made. Only numbers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RdpCounts {
    /// Calls of `commands`.
    pub commands: u64,
    /// The words in them.
    pub words: u64,
    /// The ranges in `pending` after each of them, added up, and the most.
    pub pending_ranges: u64,
    /// The most of them.
    pub most_pending_ranges: u64,
    /// Calls of `finish` that had something to finish, by [`User`] and by whether a read (0) or a write (1) needed it, or all (2).
    pub finishes: [[u64; 3]; USERS],
    /// The host's nanoseconds that they waited for the GPU, in the same order, while the RDP's waits are timed.
    pub finish_nanos: [[u64; 3]; USERS],
    /// Pictures.
    pub pictures: u64,
    /// The host's nanoseconds that pictures waited for the GPU, after the `finish` before them, while the RDP's waits are timed.
    pub picture_nanos: u64,
    /// Calls of `send`: writes where commands that the GPU did not have yet could read.
    pub sends: u64,
    /// Calls of `write`.
    pub writes: u64,
    /// Their bytes.
    pub bytes: u64,
    /// Changes of ninth bits.
    pub ninth_writes: u64,
    /// The RSP's reads of the command interface's registers, which programs use to wait for room for commands.
    pub rsp_register_reads: u64,
    /// The same, for each register (0 to 7).
    pub rsp_register_reads_each: [u64; 8],
    /// How many of them gave what the read of that register before gave.
    pub rsp_register_reads_same: [u64; 8],
    /// What each register gave last, for the count above.
    pub rsp_register_last: [u32; 8],
}

/// The memory's bytes, and the RDP that shares them.
#[derive(Debug)]
pub(crate) struct Memory<R> {
    pub(crate) rdp: R,
    size: u32,
    /// Whole commands that have started, and that the RDP does not have yet.
    started: Vec<u64>,
    /// The RDP has nothing that is not finished.
    quiet: bool,
    /// Why the RDP cannot go on. Then the memory is not what it would have left.
    error: Option<String>,
    /// What other writes put in the ninth bits ([`crate::timing::NINTH_BITS`]). It is an option, and in no state.
    pub(crate) ninth_bits: crate::NinthBits,
    /// **For developers:** who uses it now, and what was counted.
    pub(crate) user: User,
    pub(crate) counts: RdpCounts,
    /// Whether a picture was started without waiting, and whether the VI showed something then. It is in no state.
    pub(crate) picture_started: Option<bool>,
    /// Whether that picture is at the render scale.
    pub(crate) picture_scaled: bool,
}

impl<R: Rdp> Memory<R> {
    pub(crate) fn new(rdp: R, size: u32) -> Self {
        let started = Vec::with_capacity(KEPT + 32);
        Self {
            rdp,
            size,
            started,
            quiet: true,
            error: None,
            ninth_bits: crate::timing::NINTH_BITS,
            user: User::Processor,
            counts: RdpCounts::default(),
            picture_started: None,
            picture_scaled: false,
        }
    }

    pub(crate) fn size(&self) -> u32 {
        self.size
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Notes why the RDP cannot go on. The first reason stays.
    pub(crate) fn fail(&mut self, why: String) {
        self.error.get_or_insert(why);
    }

    /// All of it was replaced by a state, so that the RDP can go on if it took its part. What was wrong before no longer matters.
    pub(crate) fn replaced(&mut self, result: Result<(), String>) {
        self.started.clear();
        self.quiet = true;
        self.error = result.err();
    }

    /// A command has started.
    pub(crate) fn start(&mut self, words: &[u64]) {
        self.started.extend_from_slice(words);
        if self.started.len() >= KEPT {
            self.hand_over();
        }
    }

    /// The RDP gets all commands that have started.
    pub(crate) fn hand_over(&mut self) {
        if self.started.is_empty() {
            return;
        }
        if self.error.is_none() {
            self.quiet = false;
            self.counts.commands += 1;
            self.counts.words += self.started.len() as u64;
            if let Err(why) = self.rdp.commands(&self.started) {
                self.fail(why);
            }
            let ranges = self.rdp.pending().len() as u64;
            self.counts.pending_ranges += ranges;
            self.counts.most_pending_ranges = self.counts.most_pending_ranges.max(ranges);
        }
        self.started.clear();
    }

    /// Everything that has started is done.
    pub(crate) fn finish(&mut self) {
        self.finish_for(2);
    }

    /// The same, and counts why: for a read (0), a write (1) or all (2).
    fn finish_for(&mut self, why: usize) {
        self.hand_over();
        if !self.quiet && self.error.is_none() {
            self.counts.finishes[self.user as usize][why] += 1;
            let before = self.rdp.waited_nanos();
            match self.rdp.finish() {
                Ok(()) => self.quiet = true,
                Err(why) => self.fail(why),
            }
            let waited = self.rdp.waited_nanos().saturating_sub(before);
            self.counts.finish_nanos[self.user as usize][why] += waited;
        }
    }

    /// Comes before this part is read, or written. **What the RDP could write** has to be finished first. **A write where commands only
    /// read** needs only that the GPU gets those commands that it does not have yet, with the bytes as they are before the write
    /// ([`Rdp::send`]): it does not wait for the GPU, and gives the same bytes.
    fn prepare(&mut self, range: &Range<u32>, write: bool) {
        self.hand_over();
        if !self.quiet {
            if overlaps(self.rdp.pending_writes(), range) {
                self.finish_for(usize::from(write));
            } else if write && overlaps(self.rdp.unsent(), range) {
                self.counts.sends += 1;
                if let Err(why) = self.rdp.send() {
                    self.fail(why);
                }
            }
        }
    }

    /// The range of these bytes in the memory, if they are in it.
    fn range(&self, place: u32, length: usize) -> Option<Range<u32>> {
        let end = u64::from(place) + length as u64;
        (end <= u64::from(self.size)).then_some(place..end as u32)
    }

    /// Calls `each` for each piece of these bytes that one chip answers, or none: its place in the memory, whether
    /// it can be read right, and which of the bytes it is.
    fn pieces(
        &mut self,
        bank: &mut Bank,
        address: u32,
        length: usize,
        mut each: impl FnMut(&mut Self, Option<(Range<u32>, bool)>, Range<usize>),
    ) {
        if bank.chips.straight()
            && let Some(range) = self.range(address, length)
        {
            return each(self, Some((range, true)), 0..length);
        }
        let mut done = 0;
        while done < length {
            let at = address.wrapping_add(done as u32);
            let now = ((CHIP - at % CHIP) as usize).min(length - done);
            let found = bank
                .chips
                .find(at)
                .and_then(|(place, right)| self.range(place, now).map(|range| (range, right)));
            if found.is_none() {
                bank.ri.note(NO_CHIP);
            }
            if at >= 8 << 20 {
                bank.ri.note(OVER);
            }
            each(self, found, done..done + now);
            done += now;
        }
    }

    /// Reads. **Where no chip answers, it reads zeros.** n64brew's RDRAM Interface page also shows some other values there
    /// on a console. How they come about is not known, so they are not here.
    pub(crate) fn read(&mut self, bank: &mut Bank, address: u32, data: &mut [u8]) {
        self.pieces(bank, address, data.len(), |memory, found, part| {
            let data = &mut data[part];
            match found {
                Some((range, true)) => {
                    memory.prepare(&range, false);
                    let range = range.start as usize..range.end as usize;
                    match memory.rdp.bytes().get(range) {
                        Some(bytes) => data.copy_from_slice(bytes),
                        None => data.fill(0),
                    }
                }
                _ => data.fill(0),
            }
        });
    }

    /// Writes, and the ninth bits as [`crate::timing::NINTH_BITS`] says. Where no chip answers, it is lost.
    pub(crate) fn write(&mut self, bank: &mut Bank, address: u32, data: &[u8]) {
        self.pieces(bank, address, data.len(), |memory, found, part| {
            if let Some((range, _)) = found {
                memory.prepare(&range, true);
                let first = range.start;
                memory.counts.writes += 1;
                memory.counts.bytes += u64::from(range.end - range.start);
                let bytes = memory.rdp.write(range);
                if bytes.len() == part.len() {
                    bytes.copy_from_slice(&data[part.clone()]);
                    memory.write_ninth(first, &data[part]);
                }
            }
        });
    }

    /// The ninth bits of the bytes that were just written from `first` on (in the RDP's memory). Pieces begin and end at a chip's
    /// boundary or at the write's own ends, so a byte's neighbour in its 16 bits that is not in `piece` was not on the bus: it is 0 there.
    fn write_ninth(&mut self, first: u32, piece: &[u8]) {
        let end = first + piece.len() as u32;
        let words = first & !3..end.div_ceil(4) * 4;
        if words.start == first && words.end == end && self.ninth_bits == crate::NinthBits::OddByte
        {
            // Whole words, the usual case: each one's 4 bits are bit 0 of its bytes 1 and 3, and `write` prepared these bytes already
            for (word, bytes) in (first..end).step_by(4).zip(piece.as_chunks::<4>().0) {
                let bits = ((bytes[1] & 1) * 0b1100) | ((bytes[3] & 1) * 0b0011);
                self.change_ninth(word, bits, 0xF);
            }
            return;
        }
        self.prepare(&words, true);
        let lane = |place: u32| piece.get(place.wrapping_sub(first) as usize).copied();
        for word in words.step_by(4) {
            let (mut bits, mut mask) = (0, 0);
            for byte in 0..4 {
                let (place, shift) = (word + byte, 3 - byte);
                let (written, bit) = match self.ninth_bits {
                    crate::NinthBits::OddByte => (lane(place).is_some(), lane(place | 1)),
                    crate::NinthBits::OwnByte => {
                        (lane(place).is_some() || lane(place ^ 1).is_some(), lane(place))
                    }
                };
                if written {
                    mask |= 1 << shift;
                    bits |= (bit.unwrap_or(0) & 1) << shift;
                }
            }
            if mask != 0 {
                self.change_ninth(word, bits, mask);
            }
        }
    }

    /// Changes the ninth bits of a word in `mask` to `bits`. Only a change is written, so that the RDP's memory of them is not marked
    /// for nothing.
    #[inline]
    fn change_ninth(&mut self, word: u32, bits: u8, mask: u8) {
        let old = self.rdp.ninth(word);
        if old & mask != bits {
            self.counts.ninth_writes += 1;
            self.rdp.set_ninth(word, (old & !mask | bits) & 0xF);
        }
    }

    /// The ninth bits of the 4 bytes at a multiple of 4.
    pub(crate) fn ninth(&mut self, bank: &mut Bank, address: u32) -> u8 {
        let mut bits = 0;
        self.pieces(bank, address, 4, |memory, found, _| {
            if let Some((range, true)) = found {
                memory.prepare(&range, false);
                bits = memory.rdp.ninth(range.start) & 0xF;
            }
        });
        bits
    }

    /// Changes those of them that are in `mask`.
    pub(crate) fn set_ninth(&mut self, bank: &mut Bank, address: u32, bits: u8, mask: u8) {
        self.pieces(bank, address, 4, |memory, found, _| {
            if let Some((range, _)) = found {
                memory.prepare(&range, true);
                let old = memory.rdp.ninth(range.start);
                memory.counts.ninth_writes += 1;
                memory.rdp.set_ninth(range.start, (old & !mask | bits & mask) & 0xF);
            }
        });
    }
}
