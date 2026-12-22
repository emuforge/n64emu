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

// Ported for n64emu from paraLLEl-RDP's video_interface.cpp (388d70f). Changed: it is Rust, and its stages are compute shaders over buffers. A picture
// depends on nothing from the one before it, an interlaced one has only its own rows, and one that shows nothing has no pixels. The gamma
// table is made with a formula. There is no cropping, no scaling of the result for a screen, and no change of registers from line to line. The
// upscaled picture goes through the same stages at its larger size.

//! The VI's picture: what its registers say, and the passes that make it.

use std::sync::Arc;

use crate::compile::Shader;
use crate::memory::{PageSet, Rdram};
use crate::renderer::{Renderer, Upload};
use crate::vulkan::{Buffer, Groups, Part, Pipeline, Semaphore};
use crate::{Error, Gpu, Parity, Picture, ViRegisters, shaders};

/// The width of every picture.
const WIDTH: i32 = 640;
/// The most rows of a field, which are PAL's.
const ROWS: usize = 288;

const GAMMA_DITHER: u32 = 1 << 2;
const GAMMA: u32 = 1 << 3;
const DIVOT: u32 = 1 << 4;
const SERRATE: u32 = 1 << 6;
const DITHER_FILTER: u32 = 1 << 16;
/// Two bits that say what the antialiasing mode is made of. They are not the VI's own.
const AA: u32 = 1 << 17;
const SCALE: u32 = 1 << 18;
/// The bits of VI status that [`Stage::Extract`] and `ScaledExtract` depend on.
pub(crate) const EXTRACT_STATUS_MASK: u32 = 3 | AA;

/// What the VI's registers say, when they show something.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Frame {
    status: u32,
    width: i32,
    origin: i32,
    pal: bool,
    /// The same for each line that is shown: first pixel, limits for it, and where X and Y begin and how they step.
    line: [i32; 8],
    /// Where something is shown: the first pixel and row, and how many.
    area: [i32; 4],
    /// What the picture has: the same without the pixels at the sides that a line does not show (`line`'s limits), and without rows below
    /// the field's last one.
    shown: [i32; 4],
    /// The last column and row of the image in memory that are needed.
    last: [i32; 2],
    y_add: i32,
    field: Option<Parity>,
}

impl Frame {
    /// `None` if nothing is shown: the VI is off, it has no image, or the image has no area, also when its lines show no pixel or all of
    /// its rows are below the field's last.
    fn new(ViRegisters(r): &ViRegisters) -> Option<Frame> {
        let part = |register: usize, first: u32, count: u32| {
            ((r[register] >> first) & ((1 << count) - 1)) as i32
        };
        let (width, origin) = (part(2, 0, 12), part(1, 0, 24));
        // Types 0 and 1 show nothing.
        if r[0] & 2 == 0 || origin == 0 {
            return None;
        }
        let pal = part(6, 0, 10) > 525 + 25;
        let (first_column, first_line, lines) = if pal { (128, 44, 576) } else { (108, 34, 480) };
        let end = (first_line + lines) | 1;
        let (v_start, v_end) = (part(10, 16, 10).min(end), part(10, 0, 10).min(end));
        let (mut y_start, y_add) = (part(13, 16, 12), part(13, 0, 12));
        let mut rows = (v_end - v_start) >> 1;
        let mut top = (v_start - first_line) / 2;
        if top < 0 {
            y_start -= y_add * top;
            top = 0;
        }
        rows = rows.min(ROWS as i32 - top);

        let (mut x_start, x_add) = (part(12, 16, 12), part(12, 0, 12));
        let (mut left, mut right) = (part(9, 16, 10) - first_column, part(9, 0, 10) - first_column);
        // At a side of the picture that nothing is cut off from, some pixels are not shown.
        let (cut_left, cut_right) = (left < 0, right > WIDTH);
        if cut_left {
            x_start -= x_add * left;
            left = 0;
        }
        right = right.min(WIDTH);
        let columns = right - left;
        if rows <= 0 || columns <= 0 || left >= WIDTH {
            return None;
        }
        let limits = [left + if cut_left { 0 } else { 8 }, right - if cut_right { 0 } else { 7 }];
        // A field has 240 rows on NTSC: what the registers put below is outside of the scan.
        let shown_rows = rows.min(if pal { 288 } else { 240 } - top);
        if limits[1] <= limits[0] || shown_rows <= 0 {
            return None;
        }

        let mode = r[0] >> 8 & 3;
        let mut status = r[0] & (3 | GAMMA_DITHER | GAMMA | DIVOT | DITHER_FILTER);
        if mode < 2 {
            status |= AA;
        }
        if mode < 3 {
            status |= SCALE;
        }
        let field =
            (r[0] & SERRATE != 0).then_some(if r[4] & 1 == 0 { Parity::Odd } else { Parity::Even });
        Some(Frame {
            status,
            width,
            origin,
            pal,
            line: [left, limits[0], limits[1], x_start, x_add, y_start, y_add, 0],
            area: [left, top, columns, rows],
            shown: [limits[0], top, limits[1] - limits[0], shown_rows],
            last: [(x_start + columns * x_add) >> 10, (y_start + rows * y_add) >> 10],
            y_add,
            field,
        })
    }

    /// The picture at a scale of `1 << log2`.
    fn picture(&self, log2: u32) -> Picture {
        let shown = self.shown.map(|v| v << log2);
        let height = if self.pal { 288 } else { 240 };
        Picture {
            width: shown[2] as u32,
            height: shown[3] as u32,
            field: self.field,
            whole: [(WIDTH << log2) as u32, (height << log2) as u32],
            at: [shown[0] as u32, shown[1] as u32],
        }
    }

    fn divot(&self) -> bool {
        self.status & DIVOT != 0
    }

    /// If one row of the image can be used for two lines, the rows below are wrong in one of them.
    fn fetch_bug(&self) -> bool {
        self.y_add < 1024
    }

    /// The images of the stages, as columns and rows: from memory, filtered, and after the divot filter.
    fn sizes(&self) -> [[i32; 2]; 3] {
        self.sizes_to(self.last)
    }

    /// The same, for an image whose last column and row are these: at a larger scale, they are more.
    fn sizes_to(&self, last: [i32; 2]) -> [[i32; 2]; 3] {
        let ([x, y], more) = (last, if self.divot() { 2 } else { 0 });
        [[x + 6 + more, y + 5], [x + 3 + more, y + 2], [x + 2, y + 2]]
    }

    /// The first column and row of the image from memory. They are before the picture, for the filters.
    fn corner(&self) -> [i32; 2] {
        [if self.divot() { -3 } else { -2 }, -2]
    }

    /// The bytes of RDRAM that are read, as a start in RDRAM and how many. It can go past the end.
    fn reads(&self, size: u32) -> std::ops::Range<u32> {
        let pixel = if self.status & 3 == 3 { 4 } else { 2 };
        let ([columns, rows], [x, y]) = (self.sizes()[0], self.corner());
        let start = i64::from(self.origin & !(pixel - 1)) + i64::from((y * self.width + x) * pixel);
        let length = i64::from(rows * self.width + columns) * i64::from(pixel);
        let start = start.rem_euclid(i64::from(size)) as u32;
        start..start + length.min(i64::from(size)) as u32
    }
}

/// The VI's table for gamma: first for colors of 8 bits, and then for ones with 6 more bits, which dither sets.
///
/// Each entry is twice a whole square root. The base has it as a table (`luts.hpp`), and all of its 16,640 entries are the same.
static GAMMA_TABLE: [u8; 256 + 256 * 64] = {
    let mut table = [0; 256 + 256 * 64];
    let mut n = 0;
    while n < table.len() {
        let value = if n < 256 { (n as u32) << 6 } else { (n - 256) as u32 };
        table[n] = (value.isqrt() * 2) as u8;
        n += 1;
    }
    table
};

/// A shader of the VI, with the constants that it was compiled for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Stage {
    Extract { status: u32 },
    Fetch { status: u32, bug: bool },
    Divot { bug: bool },
    Scale { status: u32, bug: bool },
}

impl Stage {
    /// Its kind, status and whether it has the bug, for a list of shaders.
    pub(crate) fn parts(self) -> (u32, u32, bool) {
        match self {
            Stage::Extract { status } => (0, status, false),
            Stage::Fetch { status, bug } => (1, status, bug),
            Stage::Divot { bug } => (2, 0, bug),
            Stage::Scale { status, bug } => (3, status, bug),
        }
    }

    /// The other way round, with only the bits of the status that each kind uses.
    pub(crate) fn from_parts(kind: u32, status: u32, bug: bool) -> Option<Stage> {
        Some(match kind {
            0 => Stage::Extract { status: status & (3 | AA) },
            1 => Stage::Fetch { status: status & (AA | DITHER_FILTER), bug },
            2 => Stage::Divot { bug },
            3 => Stage::Scale { status: status & (GAMMA | GAMMA_DITHER | SCALE | AA), bug },
            _ => return None,
        })
    }
}

/// Makes the pipeline of a stage. `size` is RDRAM's size.
pub(crate) fn build(gpu: &Gpu, size: u32, stage: Stage) -> Result<Arc<Pipeline>, Error> {
    match stage {
        Stage::Extract { status } => {
            Pipeline::new(gpu, shaders::EXTRACT_VRAM, &[3], 24, &[(0, size), (1, status), (2, 0)])
        }
        Stage::Fetch { status, bug } => {
            let code = if bug { shaders::VI_FETCH_1 } else { shaders::VI_FETCH_0 };
            Pipeline::new(gpu, code, &[2], 24, &[(1, status)])
        }
        Stage::Divot { bug } => {
            let code = if bug { shaders::VI_DIVOT_1 } else { shaders::VI_DIVOT_0 };
            Pipeline::new(gpu, code, &[2], 16, &[])
        }
        Stage::Scale { status, bug } => {
            Pipeline::new(gpu, shaders::VI_SCALE, &[5], 88, &[(1, status), (2, u32::from(bug))])
        }
    }
}

/// What the VI needs of the GPU. Nothing in it says anything about an earlier picture.
#[derive(Default)]
pub(crate) struct Vi {
    /// The images between the stages, and the last one.
    images: Vec<Arc<Buffer>>,
    /// Device-local lines buffer (used on non-unified GPUs or when poison testing is active).
    lines: Option<Arc<Buffer>>,
    /// Reusable unified-memory host storage buffers for per-frame VI line descriptors.
    lines_host: Vec<Arc<Buffer>>,
    /// Static `GAMMA_TABLE`, uploaded once per `Vi`.
    gamma: Option<Arc<Buffer>>,
    /// Where the GPU puts a picture for this process, in each [`Slot`]. They are no host buffers of the renderer's, so nothing else uses them.
    result: [Option<Arc<Buffer>>; 2],
    /// The picture of each slot that was started last and not taken, with its bytes in `result`.
    started: [Option<(Picture, usize)>; 2],
}

/// Where a picture goes.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) enum Out<'a> {
    /// To this process, by [`Vi::take`].
    Host(Slot),
    /// Into a buffer that is shared with a front end.
    Shared(Shared<'a>),
    /// Into a linear DMA-BUF buffer with an aligned row stride in pixels.
    #[cfg(unix)]
    Dmabuf(DmabufOut<'a>),
}

/// A linear DMA-BUF buffer for a picture, written directly by `vi_scale`.
#[cfg(unix)]
pub(crate) struct DmabufOut<'a> {
    pub(crate) buffer: &'a Arc<Buffer>,
    /// The last field, for weaving.
    pub(crate) last: &'a Arc<Buffer>,
    /// 0: not interlaced. 1: woven with the last field. 2: woven with itself.
    pub(crate) weave: u32,
    /// Row stride in pixels (aligned to 64 pixels = 256 bytes for VA-API / NVENC).
    pub(crate) row_pixels: i32,
}

/// A shared buffer for a picture, and how the picture is put there.
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) struct Shared<'a> {
    pub(crate) buffer: &'a Arc<Buffer>,
    /// What the front end signals when it gave the buffer back, or nothing when this is its first use.
    pub(crate) released: Option<&'a Arc<Semaphore>>,
    /// What is signaled when the picture is there.
    pub(crate) ready: &'a Arc<Semaphore>,
    /// The last field, for weaving. It has room for this picture's.
    pub(crate) last: &'a Arc<Buffer>,
    /// 0: not interlaced. 1: woven with the last field, which `last` has. 2: woven with itself (each row twice).
    pub(crate) weave: u32,
}

/// Pictures of one slot do not touch those of the other.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Slot {
    /// Taken at once.
    Now,
    /// Taken later.
    Later,
}

impl Vi {
    /// An image with room for `pixels`. The same buffer is used again while it is large enough.
    fn image(
        &mut self,
        renderer: &Renderer,
        index: usize,
        pixels: usize,
    ) -> Result<Arc<Buffer>, Error> {
        let size = pixels * 4;
        match self.images.get(index) {
            Some(there) if there.size() >= size => Ok(there.clone()),
            there => {
                let replace = there.is_some();
                let made = renderer.gpu().buffer(size.next_power_of_two(), false)?;
                if replace {
                    self.images[index] = made.clone();
                } else {
                    self.images.push(made.clone());
                }
                Ok(made)
            }
        }
    }

    /// Returns the static gamma table buffer, uploading it once on first use.
    fn gamma(
        &mut self,
        renderer: &mut Renderer,
        memory: &Rdram,
        recorder: &mut crate::vulkan::Recorder,
    ) -> Result<Arc<Buffer>, Error> {
        if let Some(there) = &self.gamma {
            return Ok(there.clone());
        }
        let made = if renderer.gpu().unified() {
            let buf = renderer.gpu().buffer(GAMMA_TABLE.len(), true)?;
            buf.with(0..GAMMA_TABLE.len(), |dst| dst.copy_from_slice(&GAMMA_TABLE))?;
            buf
        } else {
            let buf = renderer.gpu().buffer(GAMMA_TABLE.len(), false)?;
            renderer.copy_up(recorder, (&Upload::default(), memory), &GAMMA_TABLE, &buf)?;
            buf
        };
        Ok(self.gamma.insert(made).clone())
    }

    /// Returns a free unified-memory storage buffer for one frame's VI line descriptors.
    fn lines_host(&mut self, renderer: &mut Renderer) -> Result<Arc<Buffer>, Error> {
        renderer.reclaim()?;
        if let Some(free) = self.lines_host.iter().find(|buf| buf.is_free()) {
            return Ok(free.clone());
        }
        let made = renderer.gpu().buffer(ROWS * 32, true)?;
        self.lines_host.push(made.clone());
        Ok(made)
    }

    /// The picture that [`Vi::start`] would make now, without its rows: `None` when the VI shows nothing. Interlaced, it has only one field's rows.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn shape(
        renderer: &Renderer,
        registers: &ViRegisters,
        scaled: bool,
    ) -> Option<Picture> {
        let frame = Frame::new(registers)?;
        let log2 = if scaled { renderer.upscaled.as_ref().map_or(0, |up| up.log2) } else { 0 };
        Some(frame.picture(log2))
    }

    /// Starts a picture on the GPU, and does not wait for it: [`Vi::take`] gives it. The GPU's copy of RDRAM has to have everything that came
    /// before it, so all commands are given to the GPU first. What the console changed is copied to the GPU here, from `memory`, but not
    /// over `written`, the bytes that commands which the GPU has could write.
    /// With `scaled`, it is made from the upscaled copy of RDRAM, at its scale, if there is one: every size and place is that many
    /// times larger, and the fetch bug is not emulated, as in the base at a larger scale. **Without it, nothing here changes.**
    pub(crate) fn start(
        &mut self,
        renderer: &mut Renderer,
        (registers, field): (&ViRegisters, u64),
        memory: &mut Rdram,
        scaled: bool,
        out: Out<'_>,
        written: &[std::ops::Range<u32>],
    ) -> Result<(), Error> {
        let slot = match &out {
            Out::Host(slot) => Some(*slot as usize),
            Out::Shared(_) => None,
            #[cfg(unix)]
            Out::Dmabuf(_) => None,
        };
        if let Some(slot) = slot {
            self.started[slot] = None;
        }
        let Some(frame) = Frame::new(registers) else {
            let Some(slot) = slot else {
                // Its `ready` would never be signaled.
                return Err(Error {
                    device_lost: false,
                    message: "a shared picture of a VI that shows nothing".into(),
                });
            };
            self.started[slot] = Some((Picture::default(), 0));
            return Ok(());
        };
        let up = if scaled { renderer.upscaled.clone() } else { None };
        let log2 = up.as_ref().map_or(0, |up| up.log2);
        let bug = frame.fetch_bug() && up.is_none();
        let layers = if bug { 2 } else { 1 };
        let [raw_size, aa_size, divot_size] = if up.is_some() {
            frame.sizes_to(frame.last.map(|last| ((last + 1) << log2) - 1))
        } else {
            frame.sizes()
        };
        let pixels = |[x, y]: [i32; 2]| x as usize * y as usize;
        // Only what is shown is made.
        let shown = frame.shown.map(|v| v << log2);
        let last = pixels([shown[2], shown[3]]);
        let raw = self.image(renderer, 0, pixels(raw_size))?;
        let aa = self.image(renderer, 1, pixels(aa_size) * layers)?;
        let divot = self.image(renderer, 2, pixels(divot_size) * layers)?;
        let unified = renderer.gpu().unified();
        let direct_host = unified && slot.is_some();
        // A shared picture goes straight into its buffer; on unified memory, a host picture writes straight into `result[slot]`.
        let result = match &out {
            Out::Host(s) if unified => {
                let idx = *s as usize;
                match &self.result[idx] {
                    Some(there) if there.size() >= last * 4 => there.clone(),
                    _ => self.result[idx]
                        .insert(renderer.gpu().buffer((last * 4).next_power_of_two(), true)?)
                        .clone(),
                }
            }
            Out::Host(_) => self.image(renderer, 3, last)?,
            Out::Shared(shared) => shared.buffer.clone(),
            #[cfg(unix)]
            Out::Dmabuf(dmabuf) => dmabuf.buffer.clone(),
        };

        let fill_lines = |dst: &mut [u8]| {
            dst.fill(0);
            let mut line = frame.line;
            for i in [0, 1, 2, 3, 5] {
                line[i] <<= log2;
            }
            let mut packed = [0u8; 32];
            for (chunk, word) in packed.as_chunks_mut::<4>().0.iter_mut().zip(line) {
                *chunk = (word as u32).to_le_bytes();
            }
            for row in frame.area[1]..frame.area[1] + frame.area[3] {
                dst[row as usize * 32..][..32].copy_from_slice(&packed);
            }
        };

        let mut needed = PageSet::new(renderer.size());
        needed.add(&frame.reads(renderer.size()), renderer.size());
        let upload = renderer.changed(memory, &needed, &needed, written);
        let mut recorder = renderer.recorder()?;
        recorder.mark("between");
        if let Out::Shared(shared) = &out {
            recorder.acquire(shared.buffer, shared.released)?;
        }
        let gamma = self.gamma(renderer, memory, &mut recorder)?;
        let lines = if unified && renderer.poison.is_none() {
            let lines = self.lines_host(renderer)?;
            lines.with(0..ROWS * 32, fill_lines)?;
            renderer.copy_upload(&mut recorder, (&upload, memory))?;
            lines
        } else {
            let mut data = vec![0u8; ROWS * 32];
            fill_lines(&mut data);
            let lines = match &self.lines {
                Some(there) => there.clone(),
                None => self.lines.insert(renderer.gpu().buffer(ROWS * 32, false)?).clone(),
            };
            if let Some(value) = renderer.poison {
                for buffer in [&raw, &aa, &divot, &result, &lines] {
                    recorder.fill(buffer, value)?;
                }
                recorder.barrier();
            }
            renderer.copy_up(&mut recorder, (&upload, memory), &data, &lines)?;
            lines
        };
        renderer.keep_upload(upload);
        if let Some(up) = &up
            && renderer.sync_scaled(&mut recorder, up, &[frame.reads(renderer.size())], 0)?
        {
            recorder.compute_barrier();
        }
        recorder.mark("vi_upload");

        let numbers = |list: &[i32]| list.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<u8>>();
        let groups = |[x, y]: [i32; 2], wide: i32| {
            Groups::Direct([(x as u32).div_ceil(wide as u32), (y as u32).div_ceil(8), 1])
        };
        let all = Part::all;
        let pixel_shift = if frame.status & 3 == 3 { 2 } else { 1 };
        let [x, y] = frame.corner();

        let extract = match &up {
            Some(up) => {
                renderer.pipeline(Shader::ScaledExtract(frame.status & (3 | AA), up.log2))?
            }
            None => {
                renderer.pipeline(Shader::Vi(Stage::Extract { status: frame.status & (3 | AA) }))?
            }
        };
        let fetch = Stage::Fetch { status: frame.status & (AA | DITHER_FILTER), bug };
        let fetch = renderer.pipeline(Shader::Vi(fetch))?;
        let divot_stage = if frame.divot() {
            Some(renderer.pipeline(Shader::Vi(Stage::Divot { bug }))?)
        } else {
            None
        };
        let scale =
            Stage::Scale { status: frame.status & (GAMMA | GAMMA_DITHER | SCALE | AA), bug };
        let scale = renderer.pipeline(Shader::Vi(scale))?;
        let stage = extract;
        let push =
            numbers(&[frame.origin >> pixel_shift, frame.width, x, y, raw_size[0], raw_size[1]]);
        let (from, hidden) = match &up {
            Some(up) => (&up.rdram, &up.hidden),
            None => (&renderer.rdram, &renderer.hidden),
        };
        let sets = [all(&raw), all(from), all(hidden)];
        recorder.run(&stage, &[&sets], &push, groups(raw_size, 16))?;
        recorder.compute_barrier();
        recorder.mark("vi_extract");

        let stage = fetch;
        let push = numbers(&[2, 2, raw_size[0], raw_size[1], aa_size[0], aa_size[1]]);
        recorder.run(&stage, &[&[all(&raw), all(&aa)]], &push, groups(aa_size, 8))?;
        recorder.compute_barrier();
        recorder.mark("vi_fetch");

        let (source, source_size) = if let Some(stage) = divot_stage {
            let push = numbers(&[aa_size[0], aa_size[1], divot_size[0], divot_size[1]]);
            recorder.run(&stage, &[&[all(&aa), all(&divot)]], &push, groups(divot_size, 8))?;
            recorder.compute_barrier();
            recorder.mark("vi_divot");
            (&divot, divot_size)
        } else {
            (&aa, aa_size)
        };

        let stage = scale;
        let top = frame.area[1];
        // No cropping, the first row, the step, the number for the noise, and no interlacing: only this field's rows are made. Then one number that
        // only fills up, the two images, and what is shown, which is the result's size.
        // At a larger scale, the rows of the lines are found by a shift.
        let mut push = numbers(&[0, 0, top << log2, frame.y_add]);
        push.extend((field as u32).to_le_bytes());
        push.extend(numbers(&[
            0,
            0,
            0,
            log2 as i32,
            0,
            source_size[0],
            source_size[1],
            shown[2],
            shown[3],
            shown[0],
            shown[1],
            shown[2],
            shown[3],
        ]));
        // Where the rows go. Woven, this field's rows are every other row of the whole picture, and the other field's are between them.
        let row_pixels = match &out {
            #[cfg(unix)]
            Out::Dmabuf(dmabuf) => dmabuf.row_pixels,
            _ => shown[2],
        };
        let weave = match (&out, frame.field) {
            (Out::Shared(shared), Some(_)) => shared.weave,
            #[cfg(unix)]
            (Out::Dmabuf(dmabuf), Some(_)) => dmabuf.weave,
            _ => 0,
        };
        let (first, other, stride) = match (weave, frame.field) {
            (0, _) | (_, None) => (0, 0, row_pixels),
            (_, Some(Parity::Even)) => (0, row_pixels, row_pixels * 2),
            (_, Some(Parity::Odd)) => (row_pixels, 0, row_pixels * 2),
        };
        push.extend(numbers(&[first, stride, other, weave as i32]));
        let kept = match &out {
            Out::Shared(shared) => shared.last.clone(),
            #[cfg(unix)]
            Out::Dmabuf(dmabuf) => dmabuf.last.clone(),
            Out::Host(_) => result.clone(),
        };
        let sets = [all(source), Part(&lines, 0..ROWS * 32), all(&gamma), all(&result), all(&kept)];
        recorder.run(&stage, &[&sets], &push, groups([shown[2], shown[3]], 8))?;
        recorder.mark("vi_scale");

        let picture = frame.picture(log2);
        let Some(slot) = slot else {
            if let Out::Shared(shared) = &out {
                recorder.release(shared.buffer, shared.ready)?;
            }
            renderer.give_back(recorder);
            return renderer.submit();
        };
        if !direct_host {
            let host = match &self.result[slot] {
                Some(there) if there.size() >= last * 4 => there.clone(),
                _ => self.result[slot].insert(renderer.gpu().buffer(last * 4, true)?).clone(),
            };
            recorder.compute_to_transfer_barrier();
            recorder.copy(&result, 0, &host, 0, last * 4)?;
            recorder.mark("vi_copy");
        }
        renderer.give_back(recorder);
        renderer.submit()?;
        self.started[slot] = Some((picture, last * 4));
        Ok(())
    }

    /// The picture that [`Vi::start`] started last, in `rgba` (which has nothing else in it then), after the GPU is done with it, or
    /// nothing. It is taken only once.
    pub(crate) fn take(
        &mut self,
        renderer: &mut Renderer,
        rgba: &mut Vec<u8>,
        slot: Slot,
    ) -> Result<Option<Picture>, Error> {
        rgba.clear();
        let Some((picture, bytes)) = self.started[slot as usize].take() else { return Ok(None) };
        if bytes > 0
            && let Some(host) = &self.result[slot as usize]
        {
            renderer.wait_for(host, crate::Why::Picture)?;
            host.with(0..bytes, |from| rgba.extend_from_slice(from))?;
        }
        Ok(Some(picture))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_registers_never_panic_and_their_images_stay_small() {
        let mut seed = 1u64;
        let mut next = || {
            seed = seed.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
            (seed >> 32) as u32
        };
        let mut shown = 0;
        for _ in 0..300_000 {
            let mut registers = [0; 14].map(|_| next());
            if next() & 1 == 0 {
                registers[9] = 108 << 16 | next() & 0x3FF;
            }
            let Some(frame) = Frame::new(&ViRegisters(registers)) else { continue };
            shown += 1;
            for [x, y] in frame.sizes() {
                assert!(x > 0 && y > 0 && x < 4096 && y < 2048, "{frame:?}");
            }
            let [first, _, shown, _] = frame.shown;
            assert!(
                first >= frame.area[0]
                    && shown > 0
                    && first + shown <= frame.area[0] + frame.area[2]
            );
            let [left, top, columns, rows] = frame.area;
            assert!(
                left >= 0
                    && top >= 0
                    && columns > 0
                    && rows > 0
                    && left + columns <= WIDTH
                    && top + rows <= ROWS as i32
            );
            for size in [0x40_0000, 0x80_0000] {
                let reads = frame.reads(size);
                assert!(
                    reads.start < size && reads.end - reads.start <= size && !reads.is_empty()
                        || frame.width == 0,
                    "{frame:?}"
                );
            }
        }
        assert!(shown > 10_000, "this hardly tested anything: {shown}");
    }

    #[test]
    fn nothing_is_shown_when_the_vi_is_off_or_has_no_image_or_no_area() {
        let mut on =
            [0x302, 0x10_0000, 320, 2, 0, 0, 525, 0, 0, 0x006C_02EC, 0x0025_01FF, 0, 0x200, 0x400];
        assert!(Frame::new(&ViRegisters(on)).is_some());
        for (register, value) in [
            (0, 0x300),
            (0, 0x301),
            (1, 0),
            (1, 0xFF00_0000),
            (9, 0),
            (9, 0x02EC_006C),
            (10, 0),
            (10, 0x01FF_0025),
        ] {
            let before = std::mem::replace(&mut on[register], value);
            assert_eq!(Frame::new(&ViRegisters(on)), None, "register {register} = {value:#x}");
            on[register] = before;
        }
    }

    #[test]
    fn interlaced_fields_say_which_rows_they_have() {
        let field = |control, line| {
            let r = [
                control,
                0x10_0000,
                320,
                2,
                line,
                0,
                525,
                0,
                0,
                0x006C_02EC,
                0x0025_01FF,
                0,
                0x200,
                0x400,
            ];
            Frame::new(&ViRegisters(r)).unwrap().field
        };
        assert_eq!([field(0x302, 0), field(0x302, 1)], [None, None]);
        assert_eq!([field(0x342, 0), field(0x342, 1)], [Some(Parity::Odd), Some(Parity::Even)]);
    }
}
