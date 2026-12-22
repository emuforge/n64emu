// Copyright (c) 2020 Themaister
//
// Permission is hereby granted, free of charge, to any person obtaining
// a copy of this software and associated documentation files (the
// "Software"), to deal in the Software without restriction, including
// without limitation the rights to use, copy, modify, merge, publish,
// distribute, sublicense, and/or sell copies of the Software, and to
// permit persons to whom the Software is furnished to do so, subject to
// the following conditions:
//
// The above copyright notice and this permission notice shall be
// included in all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
// EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
// MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.
// IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY
// CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT,
// TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
// SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

// Ported for n64emu from paraLLEl-RDP's rdp_renderer.cpp (388d70f): the order of the passes, and what each one gets. Changed: it is Rust, on
// n64emu's own Vulkan layer (`vulkan.rs`). The GPU has a copy of RDRAM, and only the pages and bytes that changed are copied between the two;
// host memory is not imported. Nothing depends on time. The upscaled copy is kept in step by n64emu's own `upscale_sync.comp`.

//! Runs batches on the GPU, and copies RDRAM there and back.
//!
//! # What keeps every index inside of its buffer
//! Commands come from games, and can hold anything. "Read" means that somebody went through the shader or the code and found the limit, which can
//! miss something. "Fuzz" means random and broken commands of every kind on a CPU device (`broken_commands_...` in `tests/gpu.rs`), which only
//! finds what changes a result: each run fills the buffers of each batch with other values first, one has no robust buffer access, and the order of
//! work changes. "Test" is a test of that limit itself. Robust buffer access is on where a device has it, as a second safety net. It is not what these
//! limits rest on.
//!
//! | What is indexed | What limits it | Known from | At the limit |
//! |---|---|---|---|
//! | RDRAM, when drawing | each index is cut to RDRAM's size, in units of 1, 2 or 4 bytes | read, fuzz | it goes on at the start |
//! | the ninth bits, when drawing | they come from that index, after it was cut, and are half as many | read, fuzz | the same |
//! | RDRAM, in a load | each address is cut to RDRAM's size, and no texel before the first one is read | read, fuzz (also at the end of RDRAM) | it goes on at the start: **a guess** |
//! | TMEM, in a load | each of 2,048 invocations has its own 16-bit word, and reads only that one | read | |
//! | TMEM after each load | instance `i + 1` is TMEM after load `i`. A draw comes after at most 254 loads, and one command alone can be up to 512, of 1,023 | read; test of random commands | a new batch |
//! | squares of the picture | a color image has up to 1,024 pixels in a row, and the scissor box ends by line 1,024 | test of random commands | |
//! | room for what is drawn in squares | the estimate of `batch.rs`, and a limit in the shader | test, against a copy of the shader's rule; the shader's limit itself, with less room | [`crate::Error`], and no result |
//! | the list of work of one state | it has one entry for each square above, and as much room | read | |
//! | spans | up to 1,025 lines for each primitive: one mode looks at the line after the last one, and it is worked out too. 32,768 lines in a batch, and 17 jobs of 64 more | test of random commands, and one on all 1,024 lines with poison; the shader's use: read | a new batch |
//! | primitives, and their shared states and tiles | up to 256 primitives, 64 states, 64 states for blending and 256 tiles in a batch. The binning shader skips what is past the last primitive | test of random commands, fuzz at each limit; the shader: read | a new batch |
//! | TMEM, for a texel | for each format and size: a mask of 4 KiB or 2 KiB (1 KiB of 16-bit words with palettes and 32 bits). A palette's entry is at most 0x3FF more than 0x400 | read, all of them | it goes on at the start |
//! | the blender's divider | a divisor from 1 to 15, and a dividend of 11 bits | read | |
//! | the tables for dither and perspective | their indexes have as many bits as the tables need | read | |
//! | the VI's images | a check before each read and write, and RDRAM as above | read; fuzz with random registers | 0 |
//! | the VI's lines and gamma table | 288 rows, and 14 bits of color with 256 more | read | |
//!
//! Other things that are not defined, and why they do not happen here. All of it is read, in every shader:
//! - **Values that nothing set:** `tests/shaders.rs` looks for them in the sources and in what was compiled. In buffers, fuzz with poison finds them.
//! - **Division:** the only one in a shader that is not by a constant is in a load, and its divisor is at least 1. Those of `batch.rs` have divisors that
//!   are not 0 on their path.
//! - **Shifts:** none is by 32 or more, or by less than 0. Masks of tiles are cut to 10, their shifts are 4 bits, and the shader uses `32 - shift` only
//!   from 11 on. Sizes of texels give shifts from 0 to 3. `findMSB` and `findLSB` give -1 for 0: they are only used on numbers that are not 0, or
//!   where -1 is made 0 or cut to a shift of 14. The delta of depth in memory is a shift of at most 15, or of at most 28 when it comes from the coverage of a 16-bit color at the
//!   same address (at most 0xE0).
//! - **Conversions:** there is no floating point in a shader, nor where `batch.rs` makes what they get (`tests/shaders.rs` checks the compiled ones).
//!   Integers become narrower by cutting their high bits, which is defined. With and without 8 and 16-bit arithmetic the same bits are kept where it was
//!   read (texture filtering, the combiner, shade), and fuzz compares both.
//! - **Loops:** they go over the bits of a number, over at most 512 candidate lines of a load, or over at most 4 lines.
//! - **Order:** a full barrier is between two passes where the second one uses what the first one wrote. Those without one between them write to different
//!   buffers. Memory of a workgroup is set before a barrier and then used. No shader uses subgroups (checked in `tests/shaders.rs`), so nothing depends on
//!   their size. Atomic counters choose where a square's work goes, and no result depends on which place it gets.
//! - **Two invocations that use the same byte:** each pixel has its own bytes of color and of depth, as an image has at most as many bytes as RDRAM. When
//!   color and depth images overlap at different addresses, each primitive is a batch of its own. It reads a copy of what was there before it, writes its
//!   color, and after a barrier its depth. When they start at the same address and a color pixel is not 2 bytes, the depth of a pixel is the color of others:
//!   then the batch reads a copy of what was there before it, and writes only color. [`crate::Rdp::overlaps`] counts both.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use crate::batch::{
    Batch, Format, GROUP, LOADS, PRIMITIVES, S_UPSCALING_SHIFT, SIZE, SPANS, STATIC_STATES, TILE,
    TILE_INSTANCES, Target, wrapped,
};
use crate::compile::{self, Compiler, Shader};
use crate::memory::{PAGE, PageSet, Rdram, pack_ninth, unpack_ninth};
use crate::vulkan::{Buffer, Groups, Part, Pipeline, Recorder, Spare, Submitted};
use crate::{Error, Gpu};

/// The blender's divider, as a table from paraLLEl-RDP (its `luts.hpp`): 16 divisors with 2,048 dividends each.
const DIVIDE: &[u8; 0x8000] = include_bytes!("blender_divide.bin");

/// TMEM's size.
pub(crate) const TMEM: usize = 0x1000;
const PAGE_BYTES: usize = PAGE as usize;
/// The bytes that the GPU has for the ninth bits of one page.
const PAGE_PAIRS: usize = PAGE_BYTES / 2;
/// How many bytes the parts of one batch can have together, with what they are rounded up by.
const DATA: usize = 0x8_0000;
/// After so many batches, or so many primitives, the GPU gets them.
const MOST_BATCHES: usize = 8;
const MOST_PRIMITIVES: usize = 256;
/// A full sync gives the GPU nothing while there are at most this many pixels to work on, as each submission costs the host as much as recording a
/// batch or more. **It bounds what a picture waits longer:** more than this is given to the GPU as early as without the rule.
const MOST_PIXELS_HELD: usize = 160_000;
/// For so many full syncs after a wait for the GPU, it gets all work at once.
const HURRY: u32 = 64;
/// **For developers:** what the host does for the RDP, for [`Profile`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Work {
    /// Taking commands and putting them into batches.
    Commands,
    /// Recording a batch's work for the GPU.
    Record,
    /// Finding and copying what the console changed, for the GPU.
    Upload,
    /// Giving the GPU what was recorded.
    Submit,
    /// Asking the GPU which submissions are done, and letting go of them.
    Reclaim,
    /// Waiting for the GPU.
    Wait,
    /// Copying what the GPU wrote back to RDRAM.
    Finish,
    /// Recording a picture.
    Picture,
    /// Copying a picture out.
    Take,
}

impl Work {
    pub(crate) const ALL: [(Work, &'static str); 9] = [
        (Work::Commands, "commands"),
        (Work::Record, "record"),
        (Work::Upload, "upload"),
        (Work::Submit, "submit"),
        (Work::Reclaim, "reclaim"),
        (Work::Wait, "wait"),
        (Work::Finish, "finish"),
        (Work::Picture, "picture"),
        (Work::Take, "take"),
    ];
}

/// **For developers:** the host's time in each [`Work`], each without the parts inside of it, while it is on. It uses the host's clock and
/// changes no result.
#[derive(Debug, Default)]
pub(crate) struct Profile {
    pub(crate) on: bool,
    /// When each part that is going on began, and the time of the parts inside of it.
    stack: Vec<(std::time::Instant, u64)>,
    /// Calls and nanoseconds of each part.
    pub(crate) parts: [(u64, u64); Work::ALL.len()],
}

impl Profile {
    pub(crate) fn enter(&mut self) {
        if self.on {
            self.stack.push((std::time::Instant::now(), 0));
        }
    }

    pub(crate) fn exit(&mut self, part: Work) {
        if !self.on {
            return;
        }
        let Some((began, inside)) = self.stack.pop() else { return };
        let all = u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let entry = &mut self.parts[part as usize];
        entry.0 += 1;
        entry.1 += all.saturating_sub(inside);
        if let Some(outer) = self.stack.last_mut() {
            outer.1 += all;
        }
    }
}

/// **For developers:** why this process waits for the GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    Finish,
    Picture,
    State,
    Full,
}

/// How many finished submissions' objects are kept for the next ones.
const MOST_SPARE: usize = 4;

/// How many submissions the GPU can be behind before the next one waits for the first.
const MOST_SUBMITTED: usize = 16;

/// Bytes between the N64's order and the order of 32-bit numbers that the GPU has.
pub(crate) fn swap_words(from: &[u8], to: &mut [u8]) {
    for (from, to) in from.as_chunks::<4>().0.iter().zip(to.as_chunks_mut::<4>().0) {
        *to = u32::from_ne_bytes(*from).swap_bytes().to_ne_bytes();
    }
}

/// Numbers as bytes, as the GPU reads them.
pub(crate) fn bytes<const N: usize>(words: [u32; N]) -> [[u8; 4]; N] {
    words.map(u32::to_le_bytes)
}

/// The same into `to`, which has as much room.
fn put_words(words: &[u32], to: &mut [u8]) {
    for (word, to) in words.iter().zip(to.as_chunks_mut::<4>().0) {
        *to = word.to_le_bytes();
    }
}

/// What the console changed and the GPU gets next. The bytes are put together only in the buffer that they are copied from.
#[derive(Default)]
pub(crate) struct Upload {
    /// The pages whose bytes are copied, and then those whose ninth bits are, in this order.
    pages: Vec<usize>,
    ninth: Vec<usize>,
    /// Where in those, whether it goes to the ninth bits or else to RDRAM, where in that buffer, and how many bytes.
    copies: Vec<(usize, bool, usize, usize)>,
}

impl Upload {
    fn clear(&mut self) {
        self.pages.clear();
        self.ninth.clear();
        self.copies.clear();
    }

    /// How many bytes it has: none when there is nothing to copy.
    fn len(&self) -> usize {
        if self.copies.is_empty() {
            0
        } else {
            self.pages.len() * PAGE_BYTES + self.ninth.len() * PAGE_PAIRS
        }
    }

    /// Puts its [`Upload::len`] bytes into `to`, in the GPU's order.
    fn fill(&self, memory: &Rdram, to: &mut [u8]) {
        if self.copies.is_empty() {
            return;
        }
        let (words, pairs) = to.split_at_mut(self.pages.len() * PAGE_BYTES);
        for (page, to) in self.pages.iter().zip(words.as_chunks_mut::<PAGE_BYTES>().0) {
            swap_words(&memory.bytes[page * PAGE_BYTES..][..PAGE_BYTES], to);
        }
        for (page, to) in self.ninth.iter().zip(pairs.as_chunks_mut::<PAGE_PAIRS>().0) {
            let packed = &memory.ninth[page * PAGE_BYTES / 8..][..PAGE_BYTES / 8];
            for (byte, to) in packed.iter().zip(to.as_chunks_mut::<4>().0) {
                *to = unpack_ninth(*byte);
            }
        }
    }

    /// Adds a copy, to the last one when it goes on from there.
    fn add(&mut self, from: usize, hidden: bool, to: usize, length: usize) {
        if let Some(last) = self.copies.last_mut()
            && last.1 == hidden
            && last.0 + last.3 == from
            && last.2 + last.3 == to
        {
            last.3 += length;
        } else if length > 0 {
            self.copies.push((from, hidden, to, length));
        }
    }
}

/// Gives `each` the parts of a page (as offsets in it) that are inside of `ranges`, or with `inside` false those outside of them. `ranges` are
/// in order and apart, in bytes of RDRAM.
fn parts_of_page(
    page: usize,
    ranges: &[Range<u32>],
    inside: bool,
    mut each: impl FnMut(Range<usize>),
) {
    let (start, end) = (page * PAGE_BYTES, (page + 1) * PAGE_BYTES);
    let mut at = start;
    let first = ranges.partition_point(|range| range.end as usize <= start);
    for range in &ranges[first..] {
        let (first, last) = ((range.start as usize).max(start), (range.end as usize).min(end));
        if first >= last {
            break;
        }
        if inside {
            each(first - start..last - start);
        } else if at < first {
            each(at - start..first - start);
        }
        at = last;
    }
    if !inside && at < end {
        each(at - start..end - start);
    }
}

/// Puts page numbers that follow each other together: first page, and how many.
fn runs(pages: &[usize]) -> Vec<(usize, usize)> {
    let mut out: Vec<(usize, usize)> = Vec::new();
    for page in pages {
        match out.last_mut() {
            Some((first, count)) if *first + *count == *page => *count += 1,
            _ => out.push((*page, 1)),
        }
    }
    out
}

/// The pages of ranges that can go past the end of RDRAM, each once and in order.
#[cfg(test)]
pub(crate) fn pages(ranges: &[Range<u32>], size: u32) -> Vec<usize> {
    let mut list: Vec<usize> = ranges
        .iter()
        .flat_map(|r| wrapped(r, size))
        .flat_map(|r| (r.start / PAGE) as usize..r.end.div_ceil(PAGE) as usize)
        .collect();
    list.sort_unstable();
    list.dedup();
    list
}

/// Pages as ranges of bytes, as the console gets them. The way that [`crate::memory::PageSet`] is checked against.
#[cfg(test)]
pub(crate) fn ranges(pages: &[usize]) -> Vec<Range<u32>> {
    runs(pages)
        .into_iter()
        .map(|(first, count)| first as u32 * PAGE..(first + count) as u32 * PAGE)
        .collect()
}

/// Which rasterizer pipeline selection strategy to use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RasterizerMode {
    /// Default: use the specialized pipeline if compiled; otherwise queue it in the background
    /// and dispatch the bit-exact ubershader for the same scale immediately without blocking.
    #[default]
    Hybrid,
    /// For tests: always dispatch the bit-exact ubershader.
    AlwaysUber,
    /// For tests: always wait for and dispatch the specialized pipeline.
    AlwaysSpecialized,
}

/// How many parts a batch has in its buffer.
const LISTS: usize = 12;

/// The parts of a batch in its buffer, and the TMEM that it draws with.
struct Parts<'a> {
    buffer: &'a Arc<Buffer>,
    places: &'a [Range<usize>],
    tmem: &'a Arc<Buffer>,
}

/// A whole buffer.
fn all(buffer: &Arc<Buffer>) -> Part<'_> {
    Part::all(buffer)
}

/// RDRAM at a larger scale, for a picture beside the exact one, with its own buffers for the work of a batch. **None of it reaches RDRAM, the
/// ninth bits, a state or the exact picture:** it is only read by [`crate::Rdp::picture_scaled`].
#[derive(Clone)]
pub(crate) struct Upscaled {
    /// The scale's power of two: 1 or 2.
    pub(crate) log2: u32,
    /// One slice of RDRAM and one of the ninth bits for each sample, as the shaders that the base made for this read them.
    pub(crate) rdram: Arc<Buffer>,
    pub(crate) hidden: Arc<Buffer>,
    /// What the upscaled copy last took from the exact RDRAM and ninth bits.
    reference: Arc<Buffer>,
    reference_hidden: Arc<Buffer>,
    spans: Arc<Buffer>,
    bins: Arc<Buffer>,
    bins_coarse: Arc<Buffer>,
    offsets: Arc<Buffer>,
    work: Arc<Buffer>,
    counts: Arc<Buffer>,
    color: Arc<Buffer>,
    depth: Arc<Buffer>,
    alpha: Arc<Buffer>,
    coverage: Arc<Buffer>,
}

impl Upscaled {
    fn new(gpu: &Gpu, size: u32, log2: u32) -> Result<Upscaled, Error> {
        let (samples, scale) = (1usize << (2 * log2), 1usize << log2);
        let squares = (SIZE * scale / TILE) * (SIZE * scale / TILE);
        let instances = compile::scaled_instances(log2);
        let pixels = instances * TILE * TILE;
        let [
            rdram,
            hidden,
            reference,
            reference_hidden,
            spans,
            bins,
            bins_coarse,
            offsets,
            work,
            counts,
            color,
            depth,
            alpha,
            coverage,
        ] = gpu.buffers([
            size as usize * samples,
            size as usize / 2 * samples,
            size as usize,
            size as usize / 2,
            (SPANS + GROUP) * scale * 64,
            PRIMITIVES / 32 * squares * 4,
            squares * 4,
            PRIMITIVES / 32 * squares * 4,
            STATIC_STATES * instances * 16,
            (STATIC_STATES + 1) * 16,
            pixels * 4,
            pixels * 4,
            pixels,
            pixels,
        ])?;
        Ok(Upscaled {
            log2,
            rdram,
            hidden,
            reference,
            reference_hidden,
            spans,
            bins,
            bins_coarse,
            offsets,
            work,
            counts,
            color,
            depth,
            alpha,
            coverage,
        })
    }

    fn buffers(&self) -> [&Arc<Buffer>; 14] {
        [
            &self.rdram,
            &self.hidden,
            &self.reference,
            &self.reference_hidden,
            &self.spans,
            &self.bins,
            &self.bins_coarse,
            &self.offsets,
            &self.work,
            &self.counts,
            &self.color,
            &self.depth,
            &self.alpha,
            &self.coverage,
        ]
    }
}

pub(crate) struct Renderer {
    gpu: Gpu,
    size: u32,
    /// RDRAM, as 32-bit numbers.
    pub(crate) rdram: Arc<Buffer>,
    /// The ninth bits: a byte with two of them for each 16 bits of RDRAM.
    pub(crate) hidden: Arc<Buffer>,
    /// RDRAM and the ninth bits before a batch whose color and depth overlap. It is made when there is one.
    before: Option<[Arc<Buffer>; 2]>,
    tmem: Arc<Buffer>,
    /// TMEM as it is after each load of a batch.
    tmem_after: Arc<Buffer>,
    spans: Arc<Buffer>,
    bins: Arc<Buffer>,
    bins_coarse: Arc<Buffer>,
    offsets: Arc<Buffer>,
    work: Arc<Buffer>,
    counts: Arc<Buffer>,
    color: Arc<Buffer>,
    depth: Arc<Buffer>,
    alpha: Arc<Buffer>,
    coverage: Arc<Buffer>,
    divide: Arc<Buffer>,
    /// The parts of the batch that is being drawn.
    data: Arc<Buffer>,
    /// Buffers that this process can reach, used again when the GPU is done with them.
    host: Vec<Arc<Buffer>>,
    /// How many squares the binning shader can take: all, but less in some tests.
    squares: u32,
    /// Compiles every shader, some of them ahead of time.
    pub(crate) compiler: Compiler,
    /// One for each state, color format, and so on. While a specialized rasterizer compiles in the
    /// background, the bit-exact ubershader for the same scale runs in its place so drawing never stalls.
    pipelines: HashMap<Shader, Arc<Pipeline>>,
    /// For tests: overrides the hybrid ubershader fallback.
    pub(crate) rasterizer_mode: RasterizerMode,
    recorder: Option<Recorder>,
    batches: usize,
    primitives: usize,
    /// The pixels of the recorded batches, at their scale: [`Batch::pixels`].
    pixels: usize,
    /// The room of the last upload, and of the sets of pages that a batch draws to.
    upload: Upload,
    drawn: PageSet,
    /// The full syncs that are left in which the GPU gets its work as soon as it is recorded, as this process waited for it not long ago.
    /// Without them, a little work ([`MOST_PIXELS_HELD`]) is held until more comes, or a picture or a [`Renderer::finish`] needs it. **No result
    /// depends on it.**
    hurry: u32,
    /// What a wait sets `hurry` to: [`HURRY`], or 0 in tests.
    hurry_after_wait: u32,
    submitted: Vec<Submitted>,
    /// The objects of finished submissions, emptied, for the next recorders.
    spare: Vec<Spare>,
    /// **For developers:** why this process waited for the GPU, and whether the host's time is measured. No result depends on them.
    pub(crate) waits: crate::Waits,
    pub(crate) time_waits: bool,
    pub(crate) profile: Profile,
    /// The upscaled copy, when there is one.
    pub(crate) upscaled: Option<Upscaled>,
    /// Pages of exact RDRAM/ninth bits that may differ from `upscaled.reference` and need a `mode = 0` sync.
    upscaled_dirty: PageSet,
    /// For tests: copies all of RDRAM each time, and not only what is needed.
    pub(crate) copy_all: bool,
    /// For tests: a number that every buffer for the work of one batch or picture is filled with before it, so that a value that the
    /// batch reads without having written it shows.
    pub(crate) poison: Option<u32>,
}

impl Renderer {
    /// For tests: makes the limit of [`binning`] less.
    pub(crate) fn limit_squares(&mut self, limit: u32) -> Result<(), Error> {
        self.squares = limit;
        Ok(())
    }

    pub(crate) fn new(gpu: &Gpu, size: u32) -> Result<Renderer, Error> {
        let squares = (SIZE / TILE) * (SIZE / TILE);
        let pixels = TILE_INSTANCES * TILE * TILE;
        let compiler = Compiler::new(gpu, size);
        compiler.ahead_core(compile::always_core());
        compiler.ahead_speculative(compile::always_speculative());
        let [
            rdram,
            hidden,
            tmem,
            tmem_after,
            spans,
            bins,
            bins_coarse,
            offsets,
            work,
            counts,
            color,
            depth,
            alpha,
            coverage,
            divide,
            data,
        ] = gpu.buffers([
            size as usize,
            size as usize / 2,
            TMEM,
            LOADS * TMEM,
            // One mode looks at the line after the last one, which can be one past the end.
            (SPANS + GROUP) * 64,
            PRIMITIVES / 32 * squares * 4,
            squares * 4,
            PRIMITIVES / 32 * squares * 4,
            STATIC_STATES * TILE_INSTANCES * 16,
            // The last one is the mark that a batch had no room.
            (STATIC_STATES + 1) * 16,
            pixels * 4,
            pixels * 4,
            pixels,
            pixels,
            DIVIDE.len(),
            DATA,
        ])?;
        let mut renderer = Renderer {
            gpu: gpu.clone(),
            size,
            rdram,
            hidden,
            before: None,
            tmem,
            tmem_after,
            spans,
            bins,
            bins_coarse,
            offsets,
            work,
            counts,
            color,
            depth,
            alpha,
            coverage,
            divide,
            data,
            host: Vec::new(),
            squares: TILE_INSTANCES as u32,
            compiler,
            pipelines: HashMap::new(),
            rasterizer_mode: RasterizerMode::Hybrid,
            recorder: None,
            batches: 0,
            primitives: 0,
            pixels: 0,
            upload: Upload::default(),
            drawn: PageSet::new(size),
            hurry: HURRY,
            hurry_after_wait: HURRY,
            submitted: Vec::new(),
            spare: Vec::new(),
            waits: crate::Waits::default(),
            time_waits: false,
            profile: Profile::default(),
            upscaled: None,
            upscaled_dirty: PageSet::new(size),
            copy_all: false,
            poison: None,
        };
        renderer.begin()?;
        Ok(renderer)
    }

    /// Gives every buffer of the GPU its first contents, so that nothing can depend on what was in its memory before.
    fn begin(&mut self) -> Result<(), Error> {
        let mut recorder = Recorder::new(&self.gpu)?;
        for buffer in [
            &self.rdram,
            &self.hidden,
            &self.tmem,
            &self.tmem_after,
            &self.spans,
            &self.bins,
            &self.bins_coarse,
            &self.offsets,
            &self.work,
            &self.counts,
            &self.color,
            &self.depth,
            &self.alpha,
            &self.coverage,
            &self.data,
        ] {
            recorder.clear(buffer)?;
        }
        for buffer in self.upscaled.iter().flat_map(Upscaled::buffers) {
            recorder.clear(buffer)?;
        }
        if let Some(up) = self.upscaled.clone() {
            recorder.barrier();
            self.clear_scaled_counts(&mut recorder, &up)?;
            self.upscaled_dirty.fill_all(self.size);
        }
        let host = self.host(DIVIDE.len())?;
        host.with(0..DIVIDE.len(), |bytes| bytes.copy_from_slice(DIVIDE))?;
        recorder.copy(&host, 0, &self.divide, 0, DIVIDE.len())?;
        recorder.barrier();
        self.clear_counts(&mut recorder)?;
        recorder.barrier();
        self.recorder = Some(recorder);
        Ok(())
    }

    /// Sets the scale of the upscaled picture: 1 is none, 2 or 4. The upscaled copy starts empty, and takes the exact RDRAM where that is not what it
    /// last took, before each batch and each picture.
    pub(crate) fn set_scale(&mut self, scale: u32) -> Result<(), Error> {
        let log2 = match scale {
            1 => None,
            2 => Some(1),
            4 => Some(2),
            _ => {
                return Err(Error {
                    device_lost: false,
                    message: format!("a scale of {scale} is not 1, 2 or 4"),
                });
            }
        };
        if self.upscaled.as_ref().map(|up| up.log2) == log2 {
            return Ok(());
        }
        self.upscaled = None;
        let Some(log2) = log2 else { return Ok(()) };
        self.compiler.ahead_core_front(compile::always_scaled_core(log2));
        self.compiler.ahead_speculative(compile::always_scaled_speculative(log2));
        let up = Upscaled::new(&self.gpu, self.size, log2)?;
        let mut recorder = self.recorder()?;
        recorder.barrier();
        for buffer in up.buffers() {
            recorder.clear(buffer)?;
        }
        recorder.barrier();
        self.clear_scaled_counts(&mut recorder, &up)?;
        recorder.barrier();
        self.recorder = Some(recorder);
        self.upscaled = Some(up);
        self.upscaled_dirty.fill_all(self.size);
        Ok(())
    }

    /// How many states a batch can have, so that the device can bind their lists of upscaled work.
    pub(crate) fn most_states(&self) -> usize {
        let Some(up) = &self.upscaled else { return STATIC_STATES };
        (self.gpu.most_bound() / (compile::scaled_instances(up.log2) * 16)).min(STATIC_STATES)
    }

    fn clear_scaled_counts(&mut self, recorder: &mut Recorder, up: &Upscaled) -> Result<(), Error> {
        let groups = Groups::Direct([(STATIC_STATES / GROUP) as u32, 1, 1]);
        let pipeline = self.pipeline(Shader::ClearCounts)?;
        recorder.run(&pipeline, &[&[Part::all(&up.counts)]], &[], groups)
    }

    /// Brings the upscaled copy in step with the exact RDRAM in these bytes: `mode` 0 before a batch or a picture, 1 after a batch (see
    /// `shaders/upscale_sync.comp`). Returns `true` if any sync dispatch was recorded.
    ///
    /// For `mode` 0, only dirty whole pages overlapping `ranges` are synced, clearing those pages from `upscaled_dirty`
    /// so repeated batches and frames over clean regions skip the pass entirely.
    pub(crate) fn sync_scaled(
        &mut self,
        recorder: &mut Recorder,
        up: &Upscaled,
        ranges: &[Range<u32>],
        mode: u32,
    ) -> Result<bool, Error> {
        let dirty;
        let to_sync: &[Range<u32>] = if mode == 0 && !self.copy_all {
            dirty = self.upscaled_dirty.take_overlapping(ranges, self.size);
            if dirty.is_empty() {
                return Ok(false);
            }
            &dirty
        } else {
            ranges
        };
        let pipeline = self.pipeline(Shader::UpscaleSync(up.log2, mode))?;
        let set = [
            all(&self.rdram),
            all(&self.hidden),
            all(&up.reference),
            all(&up.reference_hidden),
            all(&up.rdram),
            all(&up.hidden),
        ];
        let mut dispatched = false;
        for range in to_sync {
            for part in wrapped(range, self.size) {
                let (first, end) = (part.start / 8, part.end.div_ceil(8));
                if end <= first {
                    continue;
                }
                let push = bytes([first, end - first]);
                let groups = Groups::Direct([(end - first).div_ceil(64), 1, 1]);
                recorder.run(&pipeline, &[&set], push.as_flattened(), groups)?;
                dispatched = true;
            }
        }
        Ok(dispatched)
    }

    fn clear_counts(&mut self, recorder: &mut Recorder) -> Result<(), Error> {
        let groups = Groups::Direct([(STATIC_STATES / GROUP) as u32, 1, 1]);
        let pipeline = self.pipeline(Shader::ClearCounts)?;
        recorder.run(&pipeline, &[&[Part::all(&self.counts)]], &[], groups)
    }

    /// A buffer that this process can fill. It has to be recorded before another one is asked for.
    pub(crate) fn host(&mut self, size: usize) -> Result<Arc<Buffer>, Error> {
        self.reclaim()?;
        if let Some(free) =
            self.host.iter().find(|buffer| buffer.size() >= size && buffer.is_free())
        {
            return Ok(free.clone());
        }
        let made = self.gpu.buffer(size.next_power_of_two().max(0x4_0000), true)?;
        self.host.push(made.clone());
        Ok(made)
    }

    pub(crate) fn gpu(&self) -> &Gpu {
        &self.gpu
    }

    /// How much RDRAM there is.
    pub(crate) fn size(&self) -> u32 {
        self.size
    }

    /// What was recorded, to add to it. [`Renderer::give_back`] takes it again.
    pub(crate) fn give_back(&mut self, recorder: Recorder) {
        self.recorder = Some(recorder);
    }

    pub(crate) fn recorder(&mut self) -> Result<Recorder, Error> {
        match (self.recorder.take(), self.spare.pop()) {
            (Some(recorder), spare) => {
                self.spare.extend(spare);
                Ok(recorder)
            }
            (None, Some(spare)) => Recorder::again(spare),
            (None, None) => Recorder::new(&self.gpu),
        }
    }

    /// Keeps the objects of a finished submission for the next recorder, a few at most.
    fn keep_spare(&mut self, spare: Option<Spare>) {
        if self.spare.len() < MOST_SPARE {
            self.spare.extend(spare);
        }
    }

    /// Takes what the console changed on these pages. `ninth` are the pages whose ninth bits are needed. **`written` are the bytes that
    /// commands which the GPU has could write** (in order, apart, and whole 8 bytes): the GPU's copy is newer there, and the console's
    /// is not copied over it. The console never writes there before a `finish`, so all that it changed is outside of them.
    ///
    /// Its room comes from [`Renderer::upload`], where [`Renderer::keep_upload`] puts it back.
    pub(crate) fn changed(
        &mut self,
        memory: &mut Rdram,
        needed: &PageSet,
        ninth: &PageSet,
        written: &[Range<u32>],
    ) -> Upload {
        self.profile.enter();
        let mut upload = std::mem::take(&mut self.upload);
        upload.clear();
        if self.copy_all {
            let mut all = PageSet::new(self.size);
            all.fill_all(self.size);
            memory.changed.take_all(&all, &mut upload.pages);
            memory.changed_ninth.take_all(&all, &mut upload.ninth);
        } else {
            memory.changed.take_all(needed, &mut upload.pages);
            memory.changed_ninth.take_all(ninth, &mut upload.ninth);
        }
        for i in 0..upload.pages.len() {
            let (page, from) = (upload.pages[i], i * PAGE_BYTES);
            parts_of_page(page, written, false, |part| {
                upload.add(from + part.start, false, page * PAGE_BYTES + part.start, part.len());
            });
        }
        let pairs = upload.pages.len() * PAGE_BYTES;
        for i in 0..upload.ninth.len() {
            let (page, from) = (upload.ninth[i], pairs + i * PAGE_PAIRS);
            // Two bytes of RDRAM have one byte here.
            parts_of_page(page, written, false, |part| {
                let (at, length) = (part.start / 2, part.len() / 2);
                upload.add(from + at, true, page * PAGE_PAIRS + at, length);
            });
        }
        self.profile.exit(Work::Upload);
        upload
    }

    /// Keeps the room of an upload that was copied, for the next one.
    pub(crate) fn keep_upload(&mut self, upload: Upload) {
        self.upload = upload;
    }

    /// Records `upload.copies` from `host` (starting at `base`) into `rdram`/`hidden` and marks touched pages dirty for upscaling.
    fn record_upload_copies(
        &mut self,
        recorder: &mut Recorder,
        host: &Arc<Buffer>,
        base: usize,
        upload: &Upload,
    ) -> Result<(), Error> {
        for &(from, hidden, at, length) in &upload.copies {
            let buffer = if hidden { &self.hidden } else { &self.rdram };
            recorder.copy(host, base + from, buffer, at, length)?;
            if self.upscaled.is_some() {
                let range = if hidden {
                    (at * 2) as u32..((at + length) * 2) as u32
                } else {
                    at as u32..(at + length) as u32
                };
                self.upscaled_dirty.add(&range, self.size);
            }
        }
        Ok(())
    }

    /// Records the copies of `upload`, and then those of `data` to the start of the buffer for a batch.
    pub(crate) fn copy_up(
        &mut self,
        recorder: &mut Recorder,
        (upload, memory): (&Upload, &Rdram),
        data: &[u8],
        to: &Arc<Buffer>,
    ) -> Result<(), Error> {
        self.profile.enter();
        let fill = |to: &mut [u8]| to.copy_from_slice(data);
        let result = self.copy_up_untimed(recorder, (upload, memory), data.len(), fill, to);
        self.profile.exit(Work::Upload);
        result
    }

    /// The same with `length` bytes of data, which `fill` puts there.
    fn copy_up_untimed(
        &mut self,
        recorder: &mut Recorder,
        (upload, memory): (&Upload, &Rdram),
        length: usize,
        fill: impl FnOnce(&mut [u8]),
        to: &Arc<Buffer>,
    ) -> Result<(), Error> {
        let upload_len = upload.len();
        let all = upload_len + length;
        if all == 0 {
            return Ok(());
        }
        let host = self.host(all)?;
        host.with(0..all, |bytes| {
            let (first, second) = bytes.split_at_mut(upload_len);
            upload.fill(memory, first);
            fill(second);
        })?;
        recorder.compute_to_transfer_barrier();
        self.record_upload_copies(recorder, &host, 0, upload)?;
        if length != 0 {
            recorder.copy(&host, upload_len, to, 0, length)?;
        }
        recorder.transfer_to_compute_barrier();
        Ok(())
    }

    /// Copies only CPU RDRAM/ninth-bit changes (`upload`) to the GPU, doing nothing if empty.
    pub(crate) fn copy_upload(
        &mut self,
        recorder: &mut Recorder,
        (upload, memory): (&Upload, &Rdram),
    ) -> Result<(), Error> {
        if upload.copies.is_empty() {
            return Ok(());
        }
        self.profile.enter();
        let result = self.copy_upload_untimed(recorder, (upload, memory));
        self.profile.exit(Work::Upload);
        result
    }

    fn copy_upload_untimed(
        &mut self,
        recorder: &mut Recorder,
        (upload, memory): (&Upload, &Rdram),
    ) -> Result<(), Error> {
        let host = self.host(upload.len())?;
        host.with(0..upload.len(), |bytes| upload.fill(memory, bytes))?;
        recorder.compute_to_transfer_barrier();
        self.record_upload_copies(recorder, &host, 0, upload)?;
        recorder.transfer_to_compute_barrier();
        Ok(())
    }

    /// Uploads CPU RDRAM changes (`upload`) and prepares the batch data buffer. On unified memory
    /// (without poison testing), writes the `length` bytes of `fill` directly to a host-visible `DEVICE_LOCAL` storage
    /// buffer so batches with no CPU RDRAM changes need zero GPU blits.
    fn prepare_batch(
        &mut self,
        recorder: &mut Recorder,
        (upload, memory): (&Upload, &Rdram),
        length: usize,
        fill: impl FnOnce(&mut [u8]),
    ) -> Result<Arc<Buffer>, Error> {
        self.profile.enter();
        let result = self.prepare_batch_untimed(recorder, (upload, memory), length, fill);
        self.profile.exit(Work::Upload);
        result
    }

    fn prepare_batch_untimed(
        &mut self,
        recorder: &mut Recorder,
        (upload, memory): (&Upload, &Rdram),
        length: usize,
        fill: impl FnOnce(&mut [u8]),
    ) -> Result<Arc<Buffer>, Error> {
        if !self.gpu.unified() || self.poison.is_some() {
            let buffer = self.data.clone();
            self.copy_up_untimed(recorder, (upload, memory), length, fill, &buffer)?;
            return Ok(buffer);
        }
        let host = self.host(length + upload.len())?;
        host.with(0..length + upload.len(), |bytes| {
            let (first, second) = bytes.split_at_mut(length);
            fill(first);
            upload.fill(memory, second);
        })?;
        if !upload.copies.is_empty() {
            recorder.compute_to_transfer_barrier();
            self.record_upload_copies(recorder, &host, length, upload)?;
            recorder.transfer_to_compute_barrier();
        }
        Ok(host)
    }

    /// Records a batch. `first` is the number of its first primitive since reset. `used` are the pages that it can read or write, and `written`
    /// the bytes that the batches before it could write, as [`Renderer::changed`] takes them.
    pub(crate) fn run(
        &mut self,
        batch: &Batch,
        first: u32,
        memory: &mut Rdram,
        used: &PageSet,
        written: &[Range<u32>],
    ) -> Result<(), Error> {
        self.profile.enter();
        let result = self.run_untimed(batch, first, memory, used, written);
        self.profile.exit(Work::Record);
        result
    }

    fn run_untimed(
        &mut self,
        batch: &Batch,
        first: u32,
        memory: &mut Rdram,
        used: &PageSet,
        written: &[Range<u32>],
    ) -> Result<(), Error> {
        if batch.is_empty() {
            return Ok(());
        }
        let draws = batch.draws();
        let image: &[Range<u32>] =
            &[batch.target.color_bytes(batch.height), batch.target.depth_bytes(batch.height)];
        let image = if draws { image } else { &[] };
        self.drawn.clear();
        for range in image {
            self.drawn.add(range, self.size);
        }
        let drawn = std::mem::take(&mut self.drawn);
        let upload = self.changed(memory, used, &drawn, written);
        self.drawn = drawn;

        // All parts of the batch, one after the other. An empty one still gets some bytes, as each shader is given a range.
        let target = batch.target;
        let (fb_size, dx_mask, dx_shift) = match target.format {
            Format::I4 => (0, 0, 0),
            Format::I8 => (1, !7, 3),
            Format::Rgba5551 | Format::Ia88 => (2, !3, 2),
            Format::Rgba8888 => (4, !1, 1),
        };
        let [statics, blends, tiles] = batch.shared();
        let lists: [&[u32]; LISTS] = [
            &batch.triangles,
            &batch.attributes,
            &batch.derived,
            &batch.scissors,
            statics,
            blends,
            tiles,
            &batch.indices,
            &batch.span_offsets,
            &batch.span_jobs,
            &batch.uploads,
            &[dx_shift, dx_mask, fb_size, first],
        ];
        let mut length = 0usize;
        let places: [Range<usize>; LISTS] = lists.map(|list| {
            let start = length.next_multiple_of(self.gpu.alignment());
            length = start + (list.len() * 4).max(16);
            start..length
        });
        let fill = |to: &mut [u8]| {
            let mut done = 0;
            for (list, place) in lists.iter().zip(&places) {
                let end = place.start + list.len() * 4;
                to[done..place.start].fill(0);
                put_words(list, &mut to[place.start..end]);
                to[end..place.end].fill(0);
                done = place.end;
            }
        };
        if length > DATA {
            return Err(Error {
                device_lost: false,
                message: "a batch is larger than its buffer".into(),
            });
        }

        // Pass 1 reads memory as it was before the batch, and writes only color. Pass 2 does the same, and writes only depth.
        let passes: &[u32] = if batch.overlaps() {
            &[1, 2]
        } else if target.same_address_other_size() {
            // Depth is not written, as it is in the color.
            &[1]
        } else {
            &[0]
        };

        let span_setup = self.pipeline(Shader::SpanSetup)?;
        let binning = self.pipeline(Shader::Binning(self.squares))?;
        let load = self.pipeline(Shader::Load)?;
        let mut recorder = self.recorder()?;
        recorder.mark("between");
        self.fill_with_poison(&mut recorder)?;
        let buffer = self.prepare_batch(&mut recorder, (&upload, memory), length, fill)?;
        self.keep_upload(upload);
        let up = if draws { self.upscaled.clone() } else { None };
        if let Some(up) = &up
            && passes == [0]
        {
            self.sync_scaled(&mut recorder, up, image, 0)?;
        }
        recorder.mark("upload");
        let part = |i: usize| Part(&buffer, places[i].clone());
        let [
            triangles,
            attributes,
            derived,
            scissors,
            statics,
            blends,
            tiles,
            indices,
            offsets,
            jobs,
            loads,
            constants,
        ] = std::array::from_fn(part);

        if draws {
            let sets: [&[Part<'_>]; 2] = [
                &[triangles.clone(), attributes.clone(), scissors.clone(), all(&self.spans)],
                std::slice::from_ref(&jobs),
            ];
            recorder.run(
                &span_setup,
                &sets,
                &[],
                Groups::Direct([(batch.span_jobs.len() / 2) as u32, 1, 1]),
            )?;
            let sets = [
                triangles.clone(),
                scissors.clone(),
                indices.clone(),
                all(&self.bins),
                all(&self.bins_coarse),
                all(&self.offsets),
                all(&self.counts),
                all(&self.work),
            ];
            let push = bytes([target.width, batch.height, batch.primitives() as u32]);
            let tile = TILE as u32;
            // A group does 32 primitives for 8 squares across and 4 down.
            let groups = [
                batch.primitives().div_ceil(32) as u32,
                target.width.div_ceil(tile * 8),
                batch.height.div_ceil(tile * 4),
            ];
            recorder.run(&binning, &[&sets], push.as_flattened(), Groups::Direct(groups))?;
        }
        let loaded = batch.loaded();
        if loaded != 0 {
            let sets: [&[Part<'_>]; 2] = [
                &[all(&self.rdram), all(&self.tmem), all(&self.tmem_after)],
                std::slice::from_ref(&loads),
            ];
            let groups = Groups::Direct([(TMEM / 2 / GROUP) as u32, 1, 1]);
            recorder.run(&load, &sets, bytes([loaded as u32]).as_flattened(), groups)?;
        }
        if draws {
            recorder.compute_indirect_barrier();
        } else {
            recorder.compute_barrier();
        }
        recorder.mark("spans_binning_loads");

        if draws {
            if self.rasterizer_mode == RasterizerMode::AlwaysSpecialized {
                // New states of a batch are compiled side by side when waiting for specialized pipelines.
                let new: Vec<Shader> = batch
                    .statics()
                    .iter()
                    .map(|state| Shader::Rasterizer(*state))
                    .filter(|shader| !self.pipelines.contains_key(shader))
                    .collect();
                if new.len() > 1 {
                    self.compiler.ahead(new);
                }
            }
            let tmem = if loaded == 0 { self.tmem.clone() } else { self.tmem_after.clone() };
            let rasterizers: Vec<Arc<Pipeline>> = batch
                .statics()
                .iter()
                .map(|state| self.rasterizer(*state, 0))
                .collect::<Result<_, _>>()?;
            let first_set = [
                triangles.clone(),
                attributes.clone(),
                derived.clone(),
                statics.clone(),
                indices.clone(),
                offsets.clone(),
                all(&self.spans),
                all(&tmem),
                tiles.clone(),
                all(&self.color),
                all(&self.depth),
                all(&self.alpha),
                all(&self.coverage),
            ];
            let size = TILE_INSTANCES * 16;
            let dispatches: Vec<_> = rasterizers
                .iter()
                .enumerate()
                .map(|(i, pipeline)| {
                    (
                        pipeline,
                        Part(&self.work, i * size..(i + 1) * size),
                        Groups::Indirect(&self.counts, i * 16),
                    )
                })
                .collect();
            recorder.run_shared_sets_0_2(
                &first_set,
                std::slice::from_ref(&constants),
                &dispatches,
            )?;
            recorder.compute_after_indirect_barrier();
            recorder.mark("rasterize");

            let before = if passes[0] != 0 {
                self.copy_before(&mut recorder)?
            } else {
                [self.rdram.clone(), self.hidden.clone()]
            };
            let pipelines = passes
                .iter()
                .map(|pass| self.blender(target, *pass))
                .collect::<Result<Vec<_>, _>>()?;
            let clear = self.pipeline(Shader::ClearCounts)?;
            let first = [
                all(&self.rdram),
                all(&self.hidden),
                all(&tmem),
                all(&self.color),
                all(&self.depth),
                all(&self.alpha),
                all(&self.coverage),
                all(&self.offsets),
                all(&before[0]),
                all(&before[1]),
            ];
            let second = [
                triangles,
                attributes,
                derived,
                scissors,
                statics,
                blends,
                indices,
                tiles,
                all(&self.spans),
                offsets,
                all(&self.divide),
                all(&self.bins),
                all(&self.bins_coarse),
            ];
            let address = match target.format {
                Format::I4 | Format::I8 => target.color,
                Format::Rgba5551 | Format::Ia88 => target.color >> 1,
                Format::Rgba8888 => target.color >> 2,
            };
            let groups_of_32 = batch.primitives().div_ceil(32) as u32;
            let push = bytes([
                address,
                target.depth >> 1,
                target.width,
                batch.height,
                (1 << groups_of_32) - 1,
            ]);
            let tile = TILE as u32;
            let groups = [target.width.div_ceil(tile), batch.height.div_ceil(tile), 1];
            for (idx, pipeline) in pipelines.iter().enumerate() {
                let sets: [&[Part<'_>]; 3] = [&first, &second, std::slice::from_ref(&constants)];
                recorder.run(pipeline, &sets, push.as_flattened(), Groups::Direct(groups))?;
                if idx + 1 == pipelines.len() {
                    let clear_groups = Groups::Direct([(STATIC_STATES / GROUP) as u32, 1, 1]);
                    recorder.run(&clear, &[&[Part::all(&self.counts)]], &[], clear_groups)?;
                }
                recorder.compute_barrier();
            }
            recorder.mark("depth_blend");
            // Where color and depth overlap, and in a batch from before the scale was set that has too many states, nothing is drawn upscaled: mark those pages dirty so the next sync takes the exact result.
            if let Some(up) = &up {
                let [written_color, written_depth] =
                    target.rows(batch.top.unwrap_or(0), batch.height);
                if passes == [0] && batch.statics().len() <= self.most_states() {
                    if self.copy_all {
                        self.sync_scaled(&mut recorder, up, image, 1)?;
                    } else {
                        let mut synced = Vec::with_capacity(2);
                        synced.push(written_color);
                        if batch.writes_depth() && target.color != target.depth {
                            synced.push(written_depth);
                        }
                        self.sync_scaled(&mut recorder, up, &synced, 1)?;
                    }
                    let parts = Parts { buffer: &buffer, places: &places, tmem: &tmem };
                    self.draw_scaled(&mut recorder, batch, up, &parts)?;
                    recorder.mark("upscaled");
                } else {
                    self.upscaled_dirty.add(&written_color, self.size);
                    if batch.writes_depth() {
                        self.upscaled_dirty.add(&written_depth, self.size);
                    }
                }
            }
        }
        self.recorder = Some(recorder);
        self.batches += 1;
        self.primitives += batch.primitives();
        let scaled = self.upscaled.as_ref().map_or(0, |up| 1 << (2 * up.log2));
        self.pixels = self.pixels.saturating_add(batch.pixels().saturating_mul(1 + scaled));
        if self.batches >= MOST_BATCHES || self.primitives >= MOST_PRIMITIVES {
            self.submit()?;
        }
        Ok(())
    }

    /// Draws a batch again at the upscaled size, after the exact one: the same parts of the batch and TMEM, and the upscaled buffers.
    fn draw_scaled(
        &mut self,
        recorder: &mut Recorder,
        batch: &Batch,
        up: &Upscaled,
        parts: &Parts<'_>,
    ) -> Result<(), Error> {
        let target = batch.target;
        let (log2, scale) = (up.log2, 1u32 << up.log2);
        let (width, height) = (target.width << log2, batch.height << log2);
        let span_setup = self.pipeline(Shader::ScaledSpanSetup(log2))?;
        let binning = self.pipeline(Shader::ScaledBinning(log2))?;
        let same = target.color == target.depth;
        let blender = self.pipeline(Shader::ScaledBlender(target.format as u32, same, log2))?;
        if self.rasterizer_mode == RasterizerMode::AlwaysSpecialized {
            let new: Vec<Shader> = batch
                .statics()
                .iter()
                .map(|state| {
                    let mut state = *state;
                    state[4] |= log2 << S_UPSCALING_SHIFT;
                    Shader::Rasterizer(state)
                })
                .filter(|shader| !self.pipelines.contains_key(shader))
                .collect();
            if new.len() > 1 {
                self.compiler.ahead(new);
            }
        }
        let rasterizers = batch
            .statics()
            .iter()
            .map(|state| {
                let mut state = *state;
                state[4] |= log2 << S_UPSCALING_SHIFT;
                self.rasterizer(state, log2)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let part = |i: usize| Part(parts.buffer, parts.places[i].clone());
        let [
            triangles,
            attributes,
            derived,
            scissors,
            statics,
            blends,
            tiles,
            indices,
            offsets,
            jobs,
            _,
            constants,
        ] = std::array::from_fn(part);

        let sets: [&[Part<'_>]; 2] = [
            &[triangles.clone(), attributes.clone(), scissors.clone(), all(&up.spans)],
            std::slice::from_ref(&jobs),
        ];
        let groups = Groups::Direct([(batch.span_jobs.len() / 2) as u32, 1, 1]);
        recorder.run(&span_setup, &sets, &[], groups)?;
        let sets = [
            triangles.clone(),
            scissors.clone(),
            indices.clone(),
            all(&up.bins),
            all(&up.bins_coarse),
            all(&up.offsets),
            all(&up.counts),
            Part(&up.work, 0..batch.statics().len() * compile::scaled_instances(log2) * 16),
        ];
        let push = bytes([width, height, batch.primitives() as u32]);
        let tile = TILE as u32;
        let groups = [
            batch.primitives().div_ceil(32) as u32,
            width.div_ceil(tile * 8),
            height.div_ceil(tile * 4),
        ];
        recorder.run(&binning, &[&sets], push.as_flattened(), Groups::Direct(groups))?;
        recorder.compute_indirect_barrier();

        let size = compile::scaled_instances(log2) * 16;
        let first_set = [
            triangles.clone(),
            attributes.clone(),
            derived.clone(),
            statics.clone(),
            indices.clone(),
            offsets.clone(),
            all(&up.spans),
            all(parts.tmem),
            tiles.clone(),
            all(&up.color),
            all(&up.depth),
            all(&up.alpha),
            all(&up.coverage),
        ];
        let dispatches: Vec<_> = rasterizers
            .iter()
            .enumerate()
            .map(|(i, pipeline)| {
                (
                    pipeline,
                    Part(&up.work, i * size..(i + 1) * size),
                    Groups::Indirect(&up.counts, i * 16),
                )
            })
            .collect();
        recorder.run_shared_sets_0_2(&first_set, std::slice::from_ref(&constants), &dispatches)?;
        recorder.compute_after_indirect_barrier();

        let first = [
            all(&up.rdram),
            all(&up.hidden),
            all(parts.tmem),
            all(&up.color),
            all(&up.depth),
            all(&up.alpha),
            all(&up.coverage),
            all(&up.offsets),
            all(&up.rdram),
            all(&up.hidden),
        ];
        let second = [
            triangles,
            attributes,
            derived,
            scissors,
            statics,
            blends,
            indices,
            tiles,
            all(&up.spans),
            offsets,
            all(&self.divide),
            all(&up.bins),
            all(&up.bins_coarse),
        ];
        let address = match target.format {
            Format::I4 | Format::I8 => target.color,
            Format::Rgba5551 | Format::Ia88 => target.color >> 1,
            Format::Rgba8888 => target.color >> 2,
        };
        let groups_of_32 = batch.primitives().div_ceil(32) as u32;
        let push = bytes([address, target.depth >> 1, width, height, (1 << groups_of_32) - 1]);
        let groups = [width.div_ceil(tile), height.div_ceil(tile), 1];
        let sets: [&[Part<'_>]; 3] = [&first, &second, std::slice::from_ref(&constants)];
        recorder.run(&blender, &sets, push.as_flattened(), Groups::Direct(groups))?;
        let _ = scale;
        self.clear_scaled_counts(recorder, up)?;
        recorder.compute_barrier();
        Ok(())
    }

    /// For tests: fills the buffers that only hold the work of one batch, if [`Renderer::poison`] says so. RDRAM, its ninth bits, TMEM and the
    /// counts of work are what the batch starts from, and are left alone.
    fn fill_with_poison(&self, recorder: &mut Recorder) -> Result<(), Error> {
        let Some(value) = self.poison else { return Ok(()) };
        for buffer in [
            &self.tmem_after,
            &self.spans,
            &self.bins,
            &self.bins_coarse,
            &self.offsets,
            &self.work,
            &self.color,
            &self.depth,
            &self.alpha,
            &self.coverage,
            &self.data,
        ]
        .into_iter()
        .chain(self.before.iter().flatten())
        {
            recorder.fill(buffer, value)?;
        }
        recorder.barrier();
        Ok(())
    }

    /// Copies the pages of [`Renderer::drawn`], which a batch can draw to, so that they can be read while the batch changes them.
    fn copy_before(&mut self, recorder: &mut Recorder) -> Result<[Arc<Buffer>; 2], Error> {
        let before = match &self.before {
            Some(there) => there.clone(),
            None => {
                let made = [
                    self.gpu.buffer(self.size as usize, false)?,
                    self.gpu.buffer(self.size as usize / 2, false)?,
                ];
                self.before.insert(made).clone()
            }
        };
        recorder.barrier();
        let mut drawn = Vec::new();
        self.drawn.pages(&mut drawn);
        for (first, count) in runs(&drawn) {
            for (from, to, unit) in
                [(&self.rdram, &before[0], PAGE_BYTES), (&self.hidden, &before[1], PAGE_PAIRS)]
            {
                recorder.copy(from, first * unit, to, first * unit, count * unit)?;
            }
        }
        recorder.barrier();
        Ok(before)
    }

    /// A shader's pipeline, which this renderer keeps once it has it.
    pub(crate) fn pipeline(&mut self, shader: Shader) -> Result<Arc<Pipeline>, Error> {
        if let Some(there) = self.pipelines.get(&shader) {
            return Ok(there.clone());
        }
        let made = self.compiler.get(shader)?;
        self.pipelines.insert(shader, made.clone());
        Ok(made)
    }

    /// Returns a rasterizer pipeline for `state` at scale `1 << log2`. In the default hybrid mode,
    /// uses the specialized pipeline if already compiled; otherwise queues it on a background thread
    /// and returns the bit-exact ubershader without waiting.
    fn rasterizer(&mut self, state: [u32; 8], log2: u32) -> Result<Arc<Pipeline>, Error> {
        match self.rasterizer_mode {
            RasterizerMode::AlwaysUber => self.pipeline(Shader::RasterizerUber(log2)),
            RasterizerMode::AlwaysSpecialized => self.pipeline(Shader::Rasterizer(state)),
            RasterizerMode::Hybrid => {
                let shader = Shader::Rasterizer(state);
                if let Some(there) = self.pipelines.get(&shader) {
                    return Ok(there.clone());
                }
                match self.compiler.try_get_or_queue(shader) {
                    Some(result) => {
                        let made = result?;
                        self.pipelines.insert(shader, made.clone());
                        Ok(made)
                    }
                    None => self.pipeline(Shader::RasterizerUber(log2)),
                }
            }
        }
    }

    /// `pass` is 0, or 1 and then 2 when color and depth overlap at different addresses.
    fn blender(&mut self, target: Target, pass: u32) -> Result<Arc<Pipeline>, Error> {
        self.pipeline(Shader::Blender(target.format as u32, target.color == target.depth, pass))
    }

    /// For tests: from now on, no wait makes the GPU get its work early.
    pub(crate) fn never_hurry(&mut self) {
        (self.hurry, self.hurry_after_wait) = (0, 0);
    }

    /// The end of a list of commands. The GPU gets what was recorded now, unless it is little and this process did not wait for the GPU lately.
    pub(crate) fn full_sync(&mut self) -> Result<(), Error> {
        if self.hurry == 0 && self.pixels <= MOST_PIXELS_HELD {
            return Ok(());
        }
        self.hurry = self.hurry.saturating_sub(1);
        self.submit()
    }

    /// Gives the GPU what was recorded.
    pub(crate) fn submit(&mut self) -> Result<(), Error> {
        self.profile.enter();
        let result = self.submit_untimed();
        self.profile.exit(Work::Submit);
        result
    }

    fn submit_untimed(&mut self) -> Result<(), Error> {
        (self.batches, self.primitives, self.pixels) = (0, 0, 0);
        if let Some(recorder) = self.recorder.take() {
            self.submitted.push(recorder.submit()?);
        }
        Ok(())
    }

    /// Lets go of the submissions that the GPU is done with, from the first on, without waiting. When there are many, it waits for the
    /// first ones, so that the GPU is never more than [`MOST_SUBMITTED`] submissions behind and their buffers are used again.
    pub(crate) fn reclaim(&mut self) -> Result<(), Error> {
        self.profile.enter();
        let result = self.reclaim_untimed();
        self.profile.exit(Work::Reclaim);
        result
    }

    fn reclaim_untimed(&mut self) -> Result<(), Error> {
        // The GPU takes them in their order: of those that it is done with, only the first `done` are known to be.
        let (mut done, mut most) = (0, 0);
        for (i, submitted) in self.submitted.iter().enumerate() {
            let is_done = done == i && submitted.is_done()?;
            if is_done {
                done = i + 1;
            } else if i + MOST_SUBMITTED >= self.submitted.len() {
                break;
            }
            most = i + 1;
        }
        let full = most > done;
        let began = self.began(full);
        for i in 0..most {
            let submitted = self.submitted.remove(0);
            self.keep_spare(submitted.wait(i < done)?);
        }
        if full {
            self.waited(Why::Full, began);
        }
        Ok(())
    }

    /// The host's clock, when waits are timed and this is one.
    fn began(&self, waits: bool) -> Option<std::time::Instant> {
        (waits && self.time_waits).then(std::time::Instant::now)
    }

    /// Counts a wait, with its time since `began`.
    fn waited(&mut self, why: Why, began: Option<std::time::Instant>) {
        self.hurry = self.hurry_after_wait;
        let wait = match why {
            Why::Finish => &mut self.waits.finish,
            Why::Picture => &mut self.waits.picture,
            Why::State => &mut self.waits.state,
            Why::Full => &mut self.waits.full,
        };
        wait.count += 1;
        if let Some(began) = began {
            wait.nanos += u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
        }
    }

    /// Waits for the submissions from the first on until none of them names `buffer`, and counts it when one was not done yet.
    pub(crate) fn wait_for(&mut self, buffer: &Arc<Buffer>, why: Why) -> Result<(), Error> {
        self.profile.enter();
        let result = self.wait_for_untimed(buffer, why);
        self.profile.exit(Work::Wait);
        result
    }

    fn wait_for_untimed(&mut self, buffer: &Arc<Buffer>, why: Why) -> Result<(), Error> {
        let began = self.began(true);
        let mut waited = false;
        while !buffer.is_free() && !self.submitted.is_empty() {
            let first = self.submitted.remove(0);
            let done = first.is_done()?;
            waited |= !done;
            self.keep_spare(first.wait(done)?);
        }
        if waited {
            self.waited(why, began);
        }
        Ok(())
    }

    /// Waits for everything that was submitted, and counts why.
    pub(crate) fn wait(&mut self, why: Why) -> Result<(), Error> {
        self.profile.enter();
        let result = self.wait_untimed(why);
        self.profile.exit(Work::Wait);
        result
    }

    fn wait_untimed(&mut self, why: Why) -> Result<(), Error> {
        let submitted = std::mem::take(&mut self.submitted);
        let began = self.began(!submitted.is_empty());
        let any = !submitted.is_empty();
        for submitted in submitted {
            self.keep_spare(submitted.wait(false)?);
        }
        if any {
            self.waited(why, began);
        }
        Ok(())
    }

    /// Runs everything, and copies these pages, with their ninth bits, to `memory`: **only the bytes in `exact`** (in order, apart, whole 8
    /// bytes), which are all that commands could write. The rest of a page is the console's, which can have changed it. With
    /// [`Renderer::copy_all`], whole pages. Nothing in `memory` changes if something fails.
    pub(crate) fn finish(
        &mut self,
        written: &[usize],
        exact: &[Range<u32>],
        memory: &mut Rdram,
    ) -> Result<(), Error> {
        self.profile.enter();
        let result = self.finish_untimed(written, exact, memory);
        self.profile.exit(Work::Finish);
        result
    }

    fn finish_untimed(
        &mut self,
        written: &[usize],
        exact: &[Range<u32>],
        memory: &mut Rdram,
    ) -> Result<(), Error> {
        let all: Vec<usize>;
        let written = if self.copy_all {
            all = (0..(self.size / PAGE) as usize).collect();
            &all[..]
        } else {
            written
        };
        if written.is_empty() {
            self.submit()?;
            return self.wait(Why::Finish);
        }
        if self.copy_all {
            // What the console changed and the GPU does not have yet would be lost.
            let upload = self.changed(memory, &PageSet::default(), &PageSet::default(), exact);
            let mut recorder = self.recorder()?;
            let buffer = self.data.clone();
            self.copy_up(&mut recorder, (&upload, memory), &[], &buffer)?;
            self.keep_upload(upload);
            self.recorder = Some(recorder);
        }
        let mut recorder = self.recorder()?;
        recorder.mark("between");
        recorder.compute_to_transfer_barrier();
        let host = self.host(written.len() * (PAGE_BYTES + PAGE_PAIRS) + 4)?;
        let pairs = written.len() * PAGE_BYTES;
        let mark = pairs + written.len() * PAGE_PAIRS;
        recorder.copy(&self.counts, STATIC_STATES * 16, &host, mark, 4)?;
        let mut done = 0;
        for (first, count) in runs(written) {
            recorder.copy(
                &self.rdram,
                first * PAGE_BYTES,
                &host,
                done * PAGE_BYTES,
                count * PAGE_BYTES,
            )?;
            recorder.copy(
                &self.hidden,
                first * PAGE_PAIRS,
                &host,
                pairs + done * PAGE_PAIRS,
                count * PAGE_PAIRS,
            )?;
            done += count;
        }
        recorder.mark("copy_back");
        self.recorder = Some(recorder);
        self.submit()?;
        self.wait(Why::Finish)?;
        if host.with(mark..mark + 4, |bytes| bytes.iter().any(|byte| *byte != 0))? {
            // Nothing of this reaches `memory`.
            let message =
                "a batch had more to draw than there is room for, so its result is not known";
            return Err(Error { device_lost: false, message: message.into() });
        }
        let copy_all = self.copy_all;
        host.with(0..pairs + written.len() * PAGE_PAIRS, |bytes| {
            let (words, hidden) = bytes.split_at(pairs);
            for (i, page) in written.iter().enumerate() {
                let everything = [Range { start: 0, end: u32::MAX }];
                let exact = if copy_all { &everything } else { exact };
                parts_of_page(*page, exact, true, |part| {
                    swap_words(
                        &words[i * PAGE_BYTES + part.start..][..part.len()],
                        &mut memory.bytes[page * PAGE_BYTES + part.start..][..part.len()],
                    );
                    let packed =
                        &mut memory.ninth[(page * PAGE_BYTES + part.start) / 8..][..part.len() / 8];
                    let pairs = &hidden[i * PAGE_PAIRS + part.start / 2..][..part.len() / 2];
                    for (packed, four) in packed.iter_mut().zip(pairs.as_chunks::<4>().0) {
                        *packed = pack_ninth(*four);
                    }
                });
            }
        })
    }

    /// TMEM in the N64's order, after everything was run.
    pub(crate) fn read_tmem(&mut self) -> Result<Vec<u8>, Error> {
        let mut recorder = self.recorder()?;
        let host = self.host(TMEM)?;
        recorder.barrier();
        recorder.copy(&self.tmem, 0, &host, 0, TMEM)?;
        self.recorder = Some(recorder);
        self.submit()?;
        self.wait(Why::State)?;
        let mut tmem = vec![0; TMEM];
        host.with(0..TMEM, |bytes| swap_words(bytes, &mut tmem))?;
        Ok(tmem)
    }

    /// Drops what was recorded and not submitted, waits for the rest, and sets TMEM. `tmem` has [`TMEM`] bytes.
    pub(crate) fn restart(&mut self, tmem: &[u8]) -> Result<(), Error> {
        self.recorder = None;
        (self.batches, self.primitives, self.pixels) = (0, 0, 0);
        self.wait(Why::State)?;
        self.begin()?;
        let mut recorder = self.recorder()?;
        let host = self.host(TMEM)?;
        host.with(0..TMEM, |bytes| swap_words(tmem, bytes))?;
        recorder.copy(&host, 0, &self.tmem, 0, TMEM)?;
        recorder.barrier();
        self.recorder = Some(recorder);
        self.submit()?;
        self.wait(Why::State)
    }
}
