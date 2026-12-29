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

#[inline(always)]
fn page_mask(range: &Range<u32>) -> u64 {
    if range.start >= range.end {
        return 0;
    }
    let lo = (range.start >> 17).min(63);
    let hi = ((range.end - 1) >> 17).min(63);
    (!0u64 << lo) & (!0u64 >> (63 - hi))
}

#[inline]
fn list_page_mask(all: &[Range<u32>]) -> u64 {
    let mut mask = 0u64;
    for range in all {
        mask |= page_mask(range);
    }
    mask
}

#[inline]
fn overlaps(all: &[Range<u32>], range: &Range<u32>) -> bool {
    all.iter().any(|other| other.start < range.end && range.start < other.end)
}

#[inline]
fn push_range<const N: usize>(
    list: &mut [Range<u32>; N],
    len: &mut usize,
    add: Range<u32>,
) -> bool {
    if add.start >= add.end {
        return true;
    }
    for slot in &mut list[..*len] {
        if add.start <= slot.end && slot.start <= add.end {
            slot.start = slot.start.min(add.start);
            slot.end = slot.end.max(add.end);
            return true;
        }
    }
    if *len < N {
        list[*len] = add;
        *len += 1;
        true
    } else {
        false
    }
}

#[inline]
fn any_overlaps(list: &[Range<u32>], range: &Range<u32>) -> bool {
    list.iter().any(|other| other.start < range.end && range.start < other.end)
}

#[inline]
const fn pixels_to_bytes_ceil(pixels: u32, size: u8) -> u32 {
    match size & 3 {
        0 => pixels.div_ceil(2),
        1 => pixels,
        2 => pixels.saturating_mul(2),
        _ => pixels.saturating_mul(4),
    }
}

#[inline]
const fn pixels_to_bytes_floor(pixels: u32, size: u8) -> u32 {
    match size & 3 {
        0 => pixels >> 1,
        1 => pixels,
        2 => pixels.saturating_mul(2),
        _ => pixels.saturating_mul(4),
    }
}

/// Conservative shadow of RDP image registers used only to defer `Memory::hand_over` when buffered
/// commands cannot possibly overlap an RDRAM access. Reset to unknown on power-on and state load.
#[derive(Clone, Debug)]
struct StartedBounds {
    color: Option<(u32, u32, u8)>,
    depth: Option<u32>,
    texture: Option<(u32, u32, u8)>,
    scissor_bottom: Option<u32>,
    tile_sizes: [u8; 8],
    writes: [Range<u32>; 4],
    writes_len: usize,
    reads: [Range<u32>; 16],
    reads_len: usize,
    write_mask: u64,
    read_mask: u64,
    unknown_write: bool,
    unknown_read: bool,
}

impl Default for StartedBounds {
    fn default() -> Self {
        Self {
            color: None,
            depth: None,
            texture: None,
            scissor_bottom: None,
            tile_sizes: [3; 8],
            writes: std::array::from_fn(|_| 0..0),
            writes_len: 0,
            reads: std::array::from_fn(|_| 0..0),
            reads_len: 0,
            write_mask: 0,
            read_mask: 0,
            unknown_write: false,
            unknown_read: false,
        }
    }
}

impl StartedBounds {
    fn clear_batch(&mut self) {
        self.writes_len = 0;
        self.reads_len = 0;
        self.write_mask = 0;
        self.read_mask = 0;
        self.unknown_write = false;
        self.unknown_read = false;
    }

    #[inline]
    fn add_write(&mut self, range: Range<u32>) {
        self.write_mask |= page_mask(&range);
        if !push_range(&mut self.writes, &mut self.writes_len, range) {
            self.unknown_write = true;
            self.write_mask = u64::MAX;
        }
    }

    #[inline]
    fn add_read(&mut self, range: Range<u32>) {
        self.read_mask |= page_mask(&range);
        if !push_range(&mut self.reads, &mut self.reads_len, range) {
            self.unknown_read = true;
            self.read_mask = u64::MAX;
        }
    }

    #[inline]
    fn mark_unknown_write(&mut self) {
        self.unknown_write = true;
        self.write_mask = u64::MAX;
    }

    #[inline]
    fn mark_unknown_read(&mut self) {
        self.unknown_read = true;
        self.read_mask = u64::MAX;
    }

    fn note(&mut self, first: u64, mem_size: u32) {
        let op = ((first >> 56) & 0x3F) as u8;
        match op {
            0x2D => {
                // SetScissor: yl is 10.2 fixed point in bits 0..12
                self.scissor_bottom = Some(((first & 0xFFF) as u32 >> 2) + 2);
            }
            0x35 => {
                // SetTile: size in bits 51..53, tile index in bits 24..27
                let tile = ((first >> 24) & 7) as usize;
                let size = ((first >> 51) & 3) as u8;
                self.tile_sizes[tile] = size;
            }
            0x3D => {
                // SetTextureImage
                let size = ((first >> 51) & 3) as u8;
                let width = (((first >> 32) & 0x3FF) as u32) + 1;
                let base = (first & 0xFF_FFFF) as u32;
                self.texture = Some((base, width, size));
            }
            0x3E => {
                // SetZImage
                self.depth = Some((first & 0xFF_FFFF) as u32);
            }
            0x3F => {
                // SetColorImage
                let size = ((first >> 51) & 3) as u8;
                let width = (((first >> 32) & 0x3FF) as u32) + 1;
                let base = (first & 0xFF_FFFF) as u32;
                self.color = Some((base, width, size));
            }
            0x08..=0x0F | 0x24 | 0x25 | 0x36 => {
                // Drawing commands can write (and read for blending/Z) color and depth images.
                let lines = self.scissor_bottom.unwrap_or(1025);
                if let Some((base, width, size)) = self.color {
                    let bytes = pixels_to_bytes_ceil(width, size)
                        .saturating_mul(lines)
                        .saturating_add(pixels_to_bytes_ceil(1024, size));
                    let end = base.saturating_add(bytes);
                    if end <= mem_size {
                        self.add_write(base..end);
                        self.add_read(base..end);
                    } else {
                        self.mark_unknown_write();
                        self.mark_unknown_read();
                    }
                } else {
                    self.mark_unknown_write();
                    self.mark_unknown_read();
                }
                if op != 0x36 {
                    if let (Some(dbase), Some((_, width, _))) = (self.depth, self.color) {
                        let bytes =
                            width.saturating_mul(2).saturating_mul(lines).saturating_add(2048);
                        let end = dbase.saturating_add(bytes);
                        if end <= mem_size {
                            self.add_write(dbase..end);
                            self.add_read(dbase..end);
                        } else {
                            self.mark_unknown_write();
                            self.mark_unknown_read();
                        }
                    } else {
                        self.mark_unknown_write();
                        self.mark_unknown_read();
                    }
                }
            }
            0x30 | 0x33 | 0x34 => {
                // Texture load commands read RDRAM from the texture image.
                if let Some((base, width, tex_size)) = self.texture {
                    let tile = ((first >> 24) & 7) as usize;
                    let size = if op == 0x30 {
                        tex_size.max(2)
                    } else {
                        tex_size.max(self.tile_sizes[tile])
                    };
                    let (start, end) = match op {
                        0x33 => {
                            let uls = ((first >> 44) & 0xFFF) as u32;
                            let ult = ((first >> 32) & 0xFFF) as u32;
                            let lrs = ((first >> 12) & 0xFFF) as u32;
                            let start_px = ult.saturating_mul(width).saturating_add(uls);
                            let end_px = ult.saturating_mul(width).saturating_add(lrs.max(uls) + 1);
                            (
                                base.saturating_add(pixels_to_bytes_floor(start_px, tex_size)) & !7,
                                base.saturating_add(pixels_to_bytes_ceil(end_px, size))
                                    .saturating_add(16),
                            )
                        }
                        _ => {
                            let uls = ((first >> 44) & 0xFFF) as u32 >> 2;
                            let ult = ((first >> 32) & 0xFFF) as u32 >> 2;
                            let lrs = ((first >> 12) & 0xFFF) as u32 >> 2;
                            let lrt = (first & 0xFFF) as u32 >> 2;
                            let start_px = ult.saturating_mul(width).saturating_add(uls);
                            let end_px = (lrt.max(ult) + 1)
                                .saturating_mul(width)
                                .saturating_add(lrs.max(uls) + 2);
                            (
                                base.saturating_add(pixels_to_bytes_floor(start_px, tex_size)) & !7,
                                base.saturating_add(pixels_to_bytes_ceil(end_px, size))
                                    .saturating_add(16),
                            )
                        }
                    };
                    if start <= end && end <= mem_size {
                        self.add_read(start..end);
                    } else {
                        self.mark_unknown_read();
                    }
                } else {
                    self.mark_unknown_read();
                }
            }
            _ => {}
        }
    }

    #[inline]
    fn may_touch(&self, range: &Range<u32>, write: bool) -> bool {
        self.unknown_write
            || any_overlaps(&self.writes[..self.writes_len], range)
            || (write && (self.unknown_read || any_overlaps(&self.reads[..self.reads_len], range)))
    }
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
    /// Conservative bounds of what `started` may read or write in RDRAM.
    bounds: StartedBounds,
    /// Conservative 128 KiB-chunk bitmasks for `rdp.pending_writes()` and `rdp.unsent()`.
    pending_write_mask: u64,
    unsent_mask: u64,
    /// It goes up with each change of `bounds` and of `rdp.pending_writes()`.
    pub(crate) rdp_changes: u64,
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
    /// Fast HLE mode: tracks DMA writes by 4 KiB page and skips per-word ninth-bit maintenance.
    pub(crate) hle: bool,
    /// Bitmask of 4 KiB RDRAM pages written via `Memory::write` (PI/SP/SI DMA) since last fastmem sync.
    pub(crate) dma_dirty: [u64; 32],
    pub(crate) dma_dirty_any: bool,
    /// **For developers:** optional RDP command tap for `--rsp-hle-compare` (`None` in normal runs).
    pub(crate) rdp_tap: Option<(Vec<u64>, Vec<u8>)>,
}

impl<R: Rdp> Memory<R> {
    pub(crate) fn new(rdp: R, size: u32) -> Self {
        let started = Vec::with_capacity(KEPT + 32);
        Self {
            rdp,
            size,
            started,
            bounds: StartedBounds::default(),
            pending_write_mask: 0,
            unsent_mask: 0,
            rdp_changes: 0,
            quiet: true,
            error: None,
            ninth_bits: crate::timing::NINTH_BITS,
            user: User::Processor,
            counts: RdpCounts::default(),
            picture_started: None,
            picture_scaled: false,
            hle: false,
            dma_dirty: [0; 32],
            dma_dirty_any: false,
            rdp_tap: None,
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
        self.bounds = StartedBounds::default();
        self.rdp_changes += 1;
        self.pending_write_mask = 0;
        self.unsent_mask = 0;
        self.quiet = true;
        self.error = result.err();
        if let Some((words, lens)) = &mut self.rdp_tap {
            words.clear();
            lens.clear();
        }
    }

    #[inline]
    fn refresh_rdp_masks(&mut self) {
        self.rdp_changes += 1;
        if self.quiet {
            self.pending_write_mask = 0;
            self.unsent_mask = 0;
        } else {
            self.pending_write_mask = list_page_mask(self.rdp.pending_writes());
            self.unsent_mask = list_page_mask(self.rdp.unsent());
        }
    }

    /// A command has started.
    pub(crate) fn start(&mut self, words: &[u64]) {
        if let Some((tap_words, tap_lens)) = &mut self.rdp_tap {
            tap_words.extend_from_slice(words);
            tap_lens.push(words.len() as u8);
        }
        if let Some(&first) = words.first() {
            self.bounds.note(first, self.size);
            self.rdp_changes += 1;
        }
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
            self.refresh_rdp_masks();
        }
        self.started.clear();
        self.bounds.clear_batch();
    }

    /// Everything that has started is done.
    pub(crate) fn finish(&mut self) {
        self.finish_for(2);
    }

    /// The same, and counts why: for a read (0), a write (1) or all (2).
    fn finish_for(&mut self, why: usize) {
        self.hand_over();
        if !self.quiet && self.error.is_none() {
            if self.hle {
                // Record RDP-written RDRAM pages in `dma_dirty` before `finish()` clears
                // `pending_writes()`, so fast HLE invalidates JIT code and lockstep shadow pages.
                for range in self.rdp.pending_writes() {
                    if range.start < range.end {
                        let first = (range.start >> 12) as usize;
                        let last = (((range.end - 1) >> 12) as usize).min(2047);
                        for page in first..=last {
                            self.dma_dirty[page >> 6] |= 1u64 << (page & 63);
                        }
                        self.dma_dirty_any = true;
                    }
                }
            }
            self.counts.finishes[self.user as usize][why] += 1;
            let before = self.rdp.waited_nanos();
            match self.rdp.finish() {
                Ok(()) => self.quiet = true,
                Err(why) => self.fail(why),
            }
            let waited = self.rdp.waited_nanos().saturating_sub(before);
            self.counts.finish_nanos[self.user as usize][why] += waited;
            self.refresh_rdp_masks();
        }
    }

    /// Comes before this part is read, or written. **What the RDP could write** has to be finished first. **A write where commands only
    /// read** needs only that the GPU gets those commands that it does not have yet, with the bytes as they are before the write
    /// ([`Rdp::send`]): it does not wait for the GPU, and gives the same bytes.
    #[inline(always)]
    fn prepare(&mut self, range: &Range<u32>, write: bool) {
        let bits = page_mask(range);
        let started_mask = if write {
            self.bounds.write_mask | self.bounds.read_mask
        } else {
            self.bounds.write_mask
        };
        if bits & started_mask != 0 && self.bounds.may_touch(range, write) {
            self.hand_over();
        }
        let rdp_mask = if write {
            self.pending_write_mask | self.unsent_mask
        } else {
            self.pending_write_mask
        };
        if bits & rdp_mask != 0 {
            self.prepare_slow(range, write);
        }
    }

    #[cold]
    fn prepare_slow(&mut self, range: &Range<u32>, write: bool) {
        if !self.quiet {
            if overlaps(self.rdp.pending_writes(), range) {
                self.finish_for(usize::from(write));
            } else if write && overlaps(self.rdp.unsent(), range) {
                self.counts.sends += 1;
                if let Err(why) = self.rdp.send() {
                    self.fail(why);
                }
                self.refresh_rdp_masks();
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
    #[inline]
    pub(crate) fn read(&mut self, bank: &mut Bank, address: u32, data: &mut [u8]) {
        if bank.chips.straight()
            && let Some(range) = self.range(address, data.len())
        {
            self.prepare(&range, false);
            let span = range.start as usize..range.end as usize;
            match self.rdp.bytes().get(span) {
                Some(bytes) => data.copy_from_slice(bytes),
                None => data.fill(0),
            }
            return;
        }
        self.read_slow(bank, address, data);
    }

    #[cold]
    fn read_slow(&mut self, bank: &mut Bank, address: u32, data: &mut [u8]) {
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

    /// Reads 4 big-endian 32-bit words (data cache line) directly into `line`.
    #[inline(always)]
    pub(crate) fn read_4_words(&mut self, bank: &mut Bank, address: u32, line: &mut [u32; 4]) {
        if bank.chips.straight()
            && let Some(range) = self.range(address, 16)
        {
            self.prepare(&range, false);
            let start = range.start as usize;
            if let Some(bytes) = self.rdp.bytes().get(start..start + 16) {
                let chunks = bytes.as_chunks::<4>().0;
                line[0] = u32::from_be_bytes(chunks[0]);
                line[1] = u32::from_be_bytes(chunks[1]);
                line[2] = u32::from_be_bytes(chunks[2]);
                line[3] = u32::from_be_bytes(chunks[3]);
            } else {
                *line = [0; 4];
            }
            return;
        }
        let mut data = [0u8; 16];
        self.read_slow(bank, address, &mut data);
        let chunks = data.as_chunks::<4>().0;
        line[0] = u32::from_be_bytes(chunks[0]);
        line[1] = u32::from_be_bytes(chunks[1]);
        line[2] = u32::from_be_bytes(chunks[2]);
        line[3] = u32::from_be_bytes(chunks[3]);
    }

    /// Reads 8 big-endian 32-bit words (instruction cache line) directly into `line`.
    #[inline(always)]
    pub(crate) fn read_8_words(&mut self, bank: &mut Bank, address: u32, line: &mut [u32; 8]) {
        if bank.chips.straight()
            && let Some(range) = self.range(address, 32)
        {
            self.prepare(&range, false);
            let start = range.start as usize;
            if let Some(bytes) = self.rdp.bytes().get(start..start + 32) {
                let chunks = bytes.as_chunks::<4>().0;
                line[0] = u32::from_be_bytes(chunks[0]);
                line[1] = u32::from_be_bytes(chunks[1]);
                line[2] = u32::from_be_bytes(chunks[2]);
                line[3] = u32::from_be_bytes(chunks[3]);
                line[4] = u32::from_be_bytes(chunks[4]);
                line[5] = u32::from_be_bytes(chunks[5]);
                line[6] = u32::from_be_bytes(chunks[6]);
                line[7] = u32::from_be_bytes(chunks[7]);
            } else {
                *line = [0; 8];
            }
            return;
        }
        let mut data = [0u8; 32];
        self.read_slow(bank, address, &mut data);
        let chunks = data.as_chunks::<4>().0;
        for i in 0..8 {
            line[i] = u32::from_be_bytes(chunks[i]);
        }
    }

    /// Reads big-endian 32-bit words directly into `line`, avoiding an intermediate byte copy on straight RDRAM.
    #[inline]
    pub(crate) fn read_words(&mut self, bank: &mut Bank, address: u32, line: &mut [u32]) {
        if let Ok(line4) = <&mut [u32; 4]>::try_from(&mut *line) {
            return self.read_4_words(bank, address, line4);
        }
        if let Ok(line8) = <&mut [u32; 8]>::try_from(&mut *line) {
            return self.read_8_words(bank, address, line8);
        }
        let len = line.len() * 4;
        if bank.chips.straight()
            && let Some(range) = self.range(address, len)
        {
            self.prepare(&range, false);
            let span = range.start as usize..range.end as usize;
            if let Some(bytes) = self.rdp.bytes().get(span) {
                for (word, chunk) in line.iter_mut().zip(bytes.as_chunks::<4>().0) {
                    *word = u32::from_be_bytes(*chunk);
                }
            } else {
                line.fill(0);
            }
            return;
        }
        let mut data = [0u8; 32];
        let data = &mut data[..len.min(32)];
        self.read_slow(bank, address, data);
        for (word, chunk) in line.iter_mut().zip(data.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*chunk);
        }
    }

    /// Marks the 4 KiB RDRAM pages covered by `range` in `dma_dirty` for fast HLE code invalidation.
    #[inline]
    fn note_dma_dirty(&mut self, range: &Range<u32>) {
        if range.start >= range.end {
            return;
        }
        let first = (range.start >> 12) as usize;
        let last = (((range.end - 1) >> 12) as usize).min(2047);
        for page in first..=last {
            self.dma_dirty[page >> 6] |= 1u64 << (page & 63);
        }
        self.dma_dirty_any = true;
    }

    /// Exposes a direct pointer to straight RDRAM for fast HLE mode, finishing any pending RDP work first.
    pub(crate) fn fastmem_rdram(&mut self, bank: &Bank) -> Option<(*mut u8, u32)> {
        if !bank.chips.straight() {
            return None;
        }
        if !self.quiet || !self.started.is_empty() {
            self.finish();
        }
        let bytes = self.rdp.write(0..self.size);
        if bytes.len() == self.size as usize { Some((bytes.as_mut_ptr(), self.size)) } else { None }
    }

    /// Exposes a safe mutable slice to straight RDRAM for the portable fast HLE interpreter,
    /// finishing any pending RDP work first.
    pub(crate) fn fastmem_rdram_slice(&mut self, bank: &Bank) -> Option<&mut [u8]> {
        if !bank.chips.straight() {
            return None;
        }
        if !self.quiet || !self.started.is_empty() {
            self.finish();
        }
        let size = self.size;
        let bytes = self.rdp.write(0..size);
        (bytes.len() == size as usize).then_some(bytes)
    }

    /// Ensures the RDP has finished any pending RDRAM writes (used by lockstep verification).
    #[inline]
    pub(crate) fn fastmem_prepare_rdp(&mut self) {
        if !self.quiet || !self.started.is_empty() {
            self.finish();
        }
    }

    /// Bitmask of 128 KiB RDRAM regions that may have pending RDP GPU writes (`pending_write_mask | bounds.write_mask`).
    #[inline]
    pub(crate) fn fastmem_rdp_write_mask(&self) -> u64 {
        self.pending_write_mask | self.bounds.write_mask
    }

    /// Whether the RDP will still write to any of these bytes, as far as it is known.
    pub(crate) fn fastmem_rdp_writes(&self, phys: u32, len: u32) -> bool {
        self.range(phys, len as usize).is_none_or(|range| {
            self.bounds.may_touch(&range, false)
                || !self.quiet && overlaps(self.rdp.pending_writes(), &range)
        })
    }

    /// Ensures any pending RDP GPU writes overlapping `[phys, phys + len)` have finished into RDRAM.
    #[inline]
    pub(crate) fn fastmem_prepare_rdp_range(&mut self, phys: u32, len: u32, write: bool) {
        if let Some(range) = self.range(phys, len as usize) {
            self.prepare(&range, write);
        }
    }

    /// Marks the 4 KiB RDRAM pages set in `dirty_pages` as CPU-written for RDP coherence without copying bytes.
    pub(crate) fn mark_written_fast(&mut self, dirty_pages: &mut [u64; 32]) {
        let mut cur_start: Option<u32> = None;
        let mut cur_end: u32 = 0;
        let size = self.size;
        for (chunk_idx, word) in dirty_pages.iter_mut().enumerate() {
            let mut bits = *word;
            if bits == 0 {
                if let Some(start) = cur_start.take() {
                    let range = start..cur_end.min(size);
                    if range.start < range.end {
                        self.prepare(&range, true);
                        let _ = self.rdp.write(range);
                    }
                }
                continue;
            }
            *word = 0;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let page = (chunk_idx * 64 + bit) as u32;
                let p_start = page << 12;
                let p_end = p_start.saturating_add(4096);
                match cur_start {
                    Some(_) if p_start == cur_end => cur_end = p_end,
                    Some(start) => {
                        let range = start..cur_end.min(size);
                        if range.start < range.end {
                            self.prepare(&range, true);
                            let _ = self.rdp.write(range);
                        }
                        cur_start = Some(p_start);
                        cur_end = p_end;
                    }
                    None => {
                        cur_start = Some(p_start);
                        cur_end = p_end;
                    }
                }
            }
        }
        if let Some(start) = cur_start {
            let range = start..cur_end.min(size);
            if range.start < range.end {
                self.prepare(&range, true);
                let _ = self.rdp.write(range);
            }
        }
    }

    /// Returns and clears the bitmask of 4 KiB pages written via `Memory::write` since the last check.
    #[inline]
    pub(crate) fn take_dma_dirty(&mut self) -> Option<[u64; 32]> {
        if !self.dma_dirty_any {
            return None;
        }
        self.dma_dirty_any = false;
        let out = self.dma_dirty;
        self.dma_dirty = [0; 32];
        Some(out)
    }

    /// Writes, and the ninth bits as [`crate::timing::NINTH_BITS`] says. Where no chip answers, it is lost.
    #[inline]
    pub(crate) fn write(&mut self, bank: &mut Bank, address: u32, data: &[u8]) {
        if bank.chips.straight()
            && let Some(range) = self.range(address, data.len())
        {
            self.prepare(&range, true);
            let first = range.start;
            let end = range.end;
            self.counts.writes += 1;
            self.counts.bytes += u64::from(end - first);
            let bytes = self.rdp.write(first..end);
            if bytes.len() == data.len() {
                bytes.copy_from_slice(data);
                if self.hle {
                    self.note_dma_dirty(&(first..end));
                } else {
                    self.write_ninth(first, data);
                }
            }
            return;
        }
        self.write_slow(bank, address, data);
    }

    #[cold]
    fn write_slow(&mut self, bank: &mut Bank, address: u32, data: &[u8]) {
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
            self.counts.ninth_writes += self.rdp.write_ninth_odd_words(first, piece);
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
