//! **Clean-room N64 Audio ABI HLE (`aspMain` ABI 1 & ABI 2).**
//!
//! Executes standard libultra audio command lists natively in Rust directly against RDRAM,
//! matching the public N64 Audio ABI specification (ADPCM decode, pitch resample, envelope
//! mixer, wet/dry mixer, stereo interleave, and 1-pole filter).

use crate::{HleBus, OsTask, UcodeKind};

// Standard N64 Audio ABI flags (public `libultra` `abi.h` constants).
const A_INIT: u8 = 0x01;
const A_LOOP: u8 = 0x02;
/// `A_RESAMPLE`: the state has input that was left over.
const A_RESAMPLE_LEFT: u8 = 0x02;
const A_LEFT: u8 = 0x02;
const A_VOL: u8 = 0x04;
const A_AUX: u8 = 0x08;

/// The bytes of [`AudioState::buf`].
const DMEM: usize = 0x10000 + 32;

/// Persistent audio HLE scratchpad and register state across audio tasks.
#[derive(Debug)]
pub struct AudioState {
    /// What the commands' DMEM addresses lead to: all that 16 bits can name, and a little more for what starts at the end.
    buf: Box<[u8; DMEM]>,
    /// 16 RDRAM segment base addresses set by `A_SEGMENT`.
    segments: [u32; 16],
    /// Loaded VADPCM codebook coefficients (up to 16 predictors * 16 taps = 256 `i16`s).
    adpcm_table: [i16; 256],
    /// Current `A_SETLOOP` physical RDRAM address.
    loop_addr: u32,
    /// `A_SETBUFF` input DMEM offset.
    in_buf: u16,
    /// `A_SETBUFF` output DMEM offset.
    out_buf: u16,
    /// `A_SETBUFF` byte count.
    count: u16,
    /// `A_SETBUFF` auxiliary dry-right DMEM offset.
    dry_right: u16,
    /// `A_SETBUFF` auxiliary wet-left DMEM offset.
    wet_left: u16,
    /// `A_SETBUFF` auxiliary wet-right DMEM offset.
    wet_right: u16,
    /// `A_SETVOL` parameters for `A_ENVMIXER`.
    vol_left: i16,
    vol_right: i16,
    vol_tgt_left: i16,
    vol_tgt_right: i16,
    vol_rate_left: u32,
    vol_rate_right: u32,
    vol_dry: i16,
    vol_wet: i16,
    /// Nintendo EAD `A_ENVSETUP1`/`A_ENVSETUP2` envelope parameters.
    /// The wet gain, with 8 bits below the point, and what each eight samples add to it.
    ead_env_reverb: u16,
    ead_env_ramp_reverb: i16,
    ead_env_ramp_l: i16,
    ead_env_ramp_r: i16,
    ead_env_vol_l: u16,
    ead_env_vol_r: u16,
    /// Nintendo EAD `A_FILTER` byte count and 8-tap FIR coefficients.
    ead_filter_count: u16,
    ead_filter_taps: [i16; 8],
    /// Reusable scratch buffer for audio command lists (avoids per-task heap allocations).
    cmd_scratch: Vec<u8>,
    /// Reusable scratch buffer for `A_RESAMPLE` input samples (avoids per-voice heap allocations).
    /// The resampler's filter, from the microcode's data.
    filter: [[i32; 4]; 64],
    /// The same as it is there.
    filter_raw: Box<[u8; 512]>,
    /// Whose data it was found in, and where.
    filter_at: Option<(u32, u32)>,
    /// Reusable scratch buffer for `A_INTERLEAVE` (avoids per-task heap allocations).
    interleave_scratch: Vec<i16>,
}

impl Default for AudioState {
    fn default() -> Self {
        Self {
            buf: vec![0u8; DMEM].into_boxed_slice().try_into().unwrap(),
            segments: [0; 16],
            adpcm_table: [0; 256],
            loop_addr: 0,
            in_buf: 0,
            out_buf: 0,
            count: 0,
            dry_right: 0,
            wet_left: 0,
            wet_right: 0,
            vol_left: 0,
            vol_right: 0,
            vol_tgt_left: 0,
            vol_tgt_right: 0,
            vol_rate_left: 0,
            vol_rate_right: 0,
            vol_dry: 0,
            vol_wet: 0,
            ead_env_reverb: 0,
            ead_env_ramp_reverb: 0,
            ead_env_ramp_l: 0,
            ead_env_ramp_r: 0,
            ead_env_vol_l: 0,
            ead_env_vol_r: 0,
            ead_filter_count: 0,
            ead_filter_taps: [0; 8],
            cmd_scratch: Vec::with_capacity(2048),
            filter: [[0; 4]; 64],
            filter_raw: Box::new([0; 512]),
            filter_at: None,
            interleave_scratch: Vec::with_capacity(512),
        }
    }
}

/// Eight samples from DMEM.
#[inline(always)]
fn get8(buf: &[u8; DMEM], at: usize) -> Eight {
    let at = at & 0xFFFE;
    let bytes: &[u8; 16] = buf[at..at + 16].try_into().unwrap_or(&[0; 16]);
    std::array::from_fn(|k| i32::from(i16::from_be_bytes([bytes[k * 2], bytes[k * 2 + 1]])))
}

/// Four samples from DMEM.
#[inline(always)]
fn four(buf: &[u8; DMEM], at: usize) -> [i32; 4] {
    let at = at & 0xFFFE;
    let bytes = u64::from_be_bytes(buf[at..at + 8].try_into().unwrap_or([0; 8]));
    [48, 32, 16, 0].map(|shift| i32::from((bytes >> shift) as i16))
}

/// Eight samples into DMEM, clamped to 16 bits.
#[inline(always)]
fn put8(buf: &mut [u8; DMEM], at: usize, eight: Eight) {
    let at = at & 0xFFFE;
    let bytes = &mut buf[at..at + 16];
    for k in 0..8 {
        bytes[k * 2..k * 2 + 2].copy_from_slice(&clamp_i16(eight[k]).to_be_bytes());
    }
}

#[inline(always)]
fn clamp_i16(v: i32) -> i16 {
    v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

/// Eight samples: what the microcode does at once.
type Eight = [i32; 8];

/// `VMULF`: the product of two numbers of 1.15 bits, rounded.
#[inline(always)]
fn mulf(a: i32, b: i32) -> i32 {
    ((a * b + 0x4000) >> 15).min(32767)
}

/// `VMULF` with 0x7FFF and `VMACF`: adds the product to `to`, rounded once. The microcode mixes so, and a loud sample loses 1 each time.
#[inline(always)]
fn mix(to: i32, a: i32, b: i32) -> i32 {
    ((to * 0x7FFF + a * b + 0x4000) >> 15).clamp(-32768, 32767)
}

/// How a microcode's `A_ENVMIXER` goes on with the volumes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Envelope {
    /// The rate is a factor for eight samples.
    Factor,
    /// The rate is added for eight samples.
    Step,
    /// The same in N-Audio, which also has the target as the highest volume when the rate's upper half is 0, and always mixes into the
    /// wet buffers.
    StepNAudio,
    /// As in N-Audio. Bit 0 of the dry gain turns the left side over, and bit 0 of the wet gain the right one.
    StepSurround,
}

/// Eight samples of ADPCM: from the two before them with the predictor's two rows, and from the residuals. The second row is also what a
/// residual adds to the samples after its own.
#[inline(always)]
fn predict(table: &[i16], l1: i32, l2: i32, x: &Eight) -> Eight {
    let mut sums: [i64; 8] = std::array::from_fn(|j| {
        i64::from(i32::from(table[j]) * l1)
            + i64::from(i32::from(table[8 + j]) * l2)
            + (i64::from(x[j]) << 11)
    });
    for k in 0..7 {
        for j in k + 1..8 {
            sums[j] += i64::from(i32::from(table[8 + j - 1 - k]) * x[k]);
        }
    }
    sums.map(|sum| (sum >> 11).clamp(-32768, 32767) as i32)
}

/// The volume of eight samples in 16.16, and how it goes on.
#[derive(Clone, Copy)]
struct Ramp {
    lanes: Eight,
    target: i32,
    /// 16.16.
    rate: u32,
    envelope: Envelope,
}

impl Ramp {
    /// The first eight samples go from `volume` in eighths of the first step. The last one is 0xFFFF/0x10000 of it.
    fn start(volume: i16, target: i16, rate: u32, envelope: Envelope) -> Self {
        let from = i64::from(volume) << 16;
        let step = if envelope == Envelope::Factor {
            ((from * i64::from(rate as i32)) >> 16) - from
        } else {
            i64::from(rate as i32)
        };
        let mut ramp = Self { lanes: [0; 8], target: i32::from(target), rate, envelope };
        for (k, lane) in ramp.lanes.iter_mut().enumerate() {
            let part = if k == 7 { 0xFFFF } else { 0x2000 * (k as i64 + 1) };
            *lane = saturate(from + ((step * part) >> 16));
        }
        ramp.hold();
        ramp
    }

    /// Each sample's volume goes on by itself.
    fn next(&mut self) {
        let rate = self.rate as i32;
        if self.envelope != Envelope::Factor {
            for lane in &mut self.lanes {
                let sum = i64::from(*lane) + i64::from(rate);
                // The halves are added one after the other, and only the upper one saturates
                *lane = (saturate(sum) & !0xFFFF) | (sum as i32 & 0xFFFF);
            }
        } else if rate != 0x1_0000 {
            for lane in &mut self.lanes {
                *lane = saturate((i64::from(*lane) * i64::from(rate)) >> 16);
            }
        }
        self.hold();
    }

    /// Stops the upper half at the target. The lower half stays as it is. On the way up, only N-Audio compares them with their signs.
    fn hold(&mut self) {
        let signed = matches!(self.envelope, Envelope::StepNAudio | Envelope::StepSurround);
        let up = (self.rate as i32 >> 16) >= i32::from(!signed);
        for lane in &mut self.lanes {
            let whole = *lane >> 16;
            let whole = match (up, signed) {
                (true, true) => whole.min(self.target),
                (true, false) => (whole & 0xFFFF).min(self.target & 0xFFFF),
                (false, _) => whole.max(self.target),
            };
            *lane = (whole << 16) | (*lane & 0xFFFF);
        }
    }

    /// The volumes times a gain.
    #[inline(always)]
    fn times(&self, gain: i32) -> Eight {
        self.lanes.map(|lane| mulf(lane >> 16, gain))
    }
}

fn saturate(v: i64) -> i32 {
    v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// Where the resampler's filter is in the microcode's data: 64 rows of 4 numbers, the last rows the first ones backwards.
fn find_filter(data: &[u8]) -> Option<usize> {
    let at = |i: usize| i16::from_be_bytes([data[i], data[i + 1]]);
    (0..=data.len().checked_sub(512)?).step_by(8).find(|&start| {
        at(start + 2) > 0x4000
            && (0..128).all(|i| at(start + i * 2) == at(start + 510 - i * 2))
            && (0..64).all(|row| {
                let sum: i32 = (0..4).map(|k| i32::from(at(start + row * 8 + k * 2))).sum();
                (0x7D00..=0x8300).contains(&sum)
            })
    })
}

impl AudioState {
    #[inline(always)]
    fn seg_addr(&self, addr: u32) -> u32 {
        let seg = ((addr >> 24) & 0x0F) as usize;
        (self.segments[seg].wrapping_add(addr & 0x00FF_FFFF)) & 0x00FF_FFFF
    }

    #[inline(always)]
    fn read_i16(&self, offset: usize) -> i16 {
        let o = offset & 0xFFFE;
        i16::from_be_bytes([self.buf[o], self.buf[o + 1]])
    }

    #[inline(always)]
    fn write_i16(&mut self, offset: usize, val: i16) {
        let o = offset & 0xFFFE;
        let b = val.to_be_bytes();
        self.buf[o] = b[0];
        self.buf[o + 1] = b[1];
    }

    /// Whole times 16 bytes, as the microcode does it.
    fn cmd_clearbuff(&mut self, w0: u32, w1: u32) {
        let addr = (w0 & 0xFFFF) as usize;
        let count = ((w1 & 0xFFFF) as usize).next_multiple_of(16);
        let end = (addr + count).min(self.buf.len());
        self.buf[addr..end].fill(0);
    }

    /// 16 bytes after the other, so that a move to a little higher up repeats what it read.
    fn cmd_dmemmove(&mut self, w0: u32, w1: u32) {
        let mut src = (w0 & 0xFFFF) as usize;
        let mut dst = ((w1 >> 16) & 0xFFFF) as usize;
        for _ in 0..((w1 & 0xFFFF) as usize).div_ceil(16) {
            if src.max(dst) + 16 > self.buf.len() {
                return;
            }
            self.buf.copy_within(src..src + 16, dst);
            src += 16;
            dst += 16;
        }
    }

    /// A DMA of the RSP into DMEM: whole times 8 bytes, from and to addresses that are.
    fn dma_read<B: HleBus>(&mut self, dmem: usize, dram: u32, count: usize, bus: &mut B) {
        let (dst, count) = (dmem & 0xFFF8, count.next_multiple_of(8));
        if count > 0 && dst + count <= self.buf.len() {
            bus.rdram_read(dram & !7, &mut self.buf[dst..dst + count]);
        }
    }

    /// The same, from DMEM.
    fn dma_write<B: HleBus>(&mut self, dmem: usize, dram: u32, count: usize, bus: &mut B) {
        let (src, count) = (dmem & 0xFFF8, count.next_multiple_of(8));
        if count > 0 && src + count <= self.buf.len() {
            bus.rdram_write(dram & !7, &self.buf[src..src + count]);
        }
    }

    fn cmd_loadadpcm<B: HleBus>(&mut self, w0: u32, w1: u32, bus: &mut B) {
        let count = ((w0 & 0xFFFF) as usize).min(self.adpcm_table.len() * 2);
        let dram = self.seg_addr(w1);
        let mut raw = [0u8; 512];
        bus.rdram_read(dram, &mut raw[..count]);
        for i in 0..(count / 2) {
            self.adpcm_table[i] = i16::from_be_bytes([raw[i * 2], raw[i * 2 + 1]]);
        }
    }

    /// `A_ADPCM`: frames of 16 samples, each with a header (a shift and the number of a predictor) and residuals of 4 bits, or of 2 with
    /// flag 4 of later EAD microcodes (`two_bits`). The 16 samples before the first frame are put before the new ones.
    fn cmd_adpcm<B: HleBus>(&mut self, flags: u8, state_addr: u32, bus: &mut B, two_bits: bool) {
        let mut state = [0u8; 32];
        if (flags & A_INIT) == 0 {
            let from = if (flags & A_LOOP) != 0 { self.loop_addr } else { state_addr };
            bus.rdram_read(from, &mut state);
        }
        let last = |at: usize| i32::from(i16::from_be_bytes([state[at], state[at + 1]]));
        let (mut l1, mut l2) = (last(28), last(30));

        let mut from = usize::from(self.in_buf);
        let mut to = usize::from(self.out_buf) & 0xFFFE;
        self.buf[to..to + 32].copy_from_slice(&state);
        for _ in 0..usize::from(self.count).div_ceil(32) {
            to += 32;
            let header = usize::from(self.buf[from & 0xFFFF]);
            let table = &self.adpcm_table[(header & 0x0F) * 16..][..16];
            let residuals: [i32; 16] = if two_bits {
                let shift = (header >> 4).min(14);
                std::array::from_fn(|i| {
                    let byte = self.buf[(from + 1 + i / 4) & 0xFFFF];
                    i32::from((byte << (i % 4 * 2)) as i8 >> 6) << shift
                })
            } else {
                let shift = (header >> 4).min(12);
                std::array::from_fn(|i| {
                    let byte = self.buf[(from + 1 + i / 2) & 0xFFFF];
                    i32::from((byte << (i % 2 * 4)) as i8 >> 4) << shift
                })
            };
            from += if two_bits { 5 } else { 9 };
            for (half, x) in residuals.as_chunks::<8>().0.iter().enumerate() {
                let y = predict(table, l1, l2, x);
                put8(&mut self.buf, to + half * 16, y);
                (l1, l2) = (y[6], y[7]);
            }
        }
        let end = to & 0xFFFE;
        state.copy_from_slice(&self.buf[end..end + 32]);
        bus.rdram_write(state_addr, &state);
    }

    /// Reads the resampler's filter from the microcode's data, which is the game's. `false` when there is none.
    fn read_filter<B: HleBus>(&mut self, task: &OsTask, bus: &mut B) -> bool {
        let data = task.ucode_data & 0x00FF_FFFF;
        let mut raw = [0u8; 512];
        if let Some((of, at)) = self.filter_at
            && of == data
        {
            bus.rdram_read(data + at, &mut raw);
            if raw == *self.filter_raw {
                return true;
            }
        }
        let mut all = [0u8; 4096];
        // Some sizes are a byte short of what the DMA takes
        let all = &mut all[..(task.ucode_data_size as usize).min(4088).next_multiple_of(8)];
        bus.rdram_read(data, all);
        self.filter_at = find_filter(all).map(|at| (data, at as u32));
        let Some((_, at)) = self.filter_at else { return false };
        self.filter_raw.copy_from_slice(&all[at as usize..at as usize + 512]);
        for (row, raw) in self.filter.iter_mut().zip(self.filter_raw.as_chunks::<8>().0) {
            for (tap, b) in row.iter_mut().zip(raw.as_chunks::<2>().0) {
                *tap = i32::from(i16::from_be_bytes(*b));
            }
        }
        true
    }

    /// `A_RESAMPLE`: each sample is made of four, with the filter's row for the position's upper 6 bits below the point. The products are
    /// rounded one by one.
    ///
    /// The state has the last 4 samples before the position, the position's lower 16 bits, and what was left of the 16 bytes of input that
    /// it stopped in, counted from `in_buf`: how many bytes, and these 16 bytes. With flag 2, they come before the input. All that comes
    /// before the input is put there in DMEM. In N-Audio and later EAD microcodes, the state is
    /// `short`: it has no input that was left, and any flag starts anew.
    fn cmd_resample<B: HleBus>(&mut self, w0: u32, w1: u32, bus: &mut B, short: bool) {
        let flags = ((w0 >> 16) & 0xFF) as u8;
        let pitch = (w0 & 0xFFFF) << 1;
        let state_addr = self.seg_addr(w1);
        // Some words of the state are not used: two, or the last three of the short one. After `A_INIT`, the RSP leaves there what its scratch had.
        let mut state = [0u8; 32];
        if (flags & A_INIT) == 0 && !(short && flags != 0) {
            bus.rdram_read(state_addr, &mut state);
        }
        let input = usize::from(self.in_buf) & 0xFFFE;
        let mut left = 0;
        if (flags & A_RESAMPLE_LEFT) != 0 && !short {
            left = usize::from(state[11] & 0x0E);
            let at = input.wrapping_sub(16) & 0xFFFE;
            self.buf[at..at + 16].copy_from_slice(&state[16..]);
        }
        let start = input.wrapping_sub(left + 8);
        let at = start & 0xFFFE;
        self.buf[at..at + 8].copy_from_slice(&state[..8]);

        // The upper half counts samples from `start`, the lower one is the place between two of them
        let mut accum = u32::from(u16::from_be_bytes([state[8], state[9]]));
        let mut out = usize::from(self.out_buf);
        for _ in 0..usize::from(self.count).div_ceil(16) {
            let mut eight = [0; 8];
            for to in &mut eight {
                let from = four(&self.buf, start.wrapping_add((accum >> 16) as usize * 2));
                let taps = &self.filter[((accum >> 10) & 0x3F) as usize];
                *to = mulf(from[0], taps[0])
                    + mulf(from[1], taps[1])
                    + mulf(from[2], taps[2])
                    + mulf(from[3], taps[3]);
                accum = accum.wrapping_add(pitch);
            }
            put8(&mut self.buf, out, eight);
            out += 16;
        }

        let at = start.wrapping_add((accum >> 16) as usize * 2);
        let now = at & 0xFFFE;
        state[..8].copy_from_slice(&self.buf[now..now + 8]);
        state[8..10].copy_from_slice(&(accum as u16).to_be_bytes());
        if short {
            bus.rdram_write(state_addr, &state[..16]);
            return;
        }
        let within = at.wrapping_add(8).wrapping_sub(input) & 0x0F;
        state[10..12].copy_from_slice(&(((16 - within) & 0x0F) as u16).to_be_bytes());
        let block = at.wrapping_add(8).wrapping_sub(within) & 0xFFFE;
        state[16..].copy_from_slice(&self.buf[block..block + 16]);
        bus.rdram_write(state_addr, &state);
    }

    fn cmd_setvol(&mut self, w0: u32, w1: u32) {
        let flags = ((w0 >> 16) & 0xFF) as u8;
        if (flags & A_AUX) != 0 {
            self.vol_dry = (w0 & 0xFFFF) as i16;
            self.vol_wet = (w1 & 0xFFFF) as i16;
        } else if (flags & A_VOL) != 0 {
            if (flags & A_LEFT) != 0 {
                self.vol_left = (w0 & 0xFFFF) as i16;
            } else {
                self.vol_right = (w0 & 0xFFFF) as i16;
            }
        } else if (flags & A_LEFT) != 0 {
            self.vol_tgt_left = (w0 & 0xFFFF) as i16;
            self.vol_rate_left = w1;
        } else {
            self.vol_tgt_right = (w0 & 0xFFFF) as i16;
            self.vol_rate_right = w1;
        }
    }

    /// `A_ENVMIXER`: mixes `in_buf` into the dry buffers, and with flag 8 (always in N-Audio) into the wet ones, with volumes that go
    /// toward a target every eight samples. Each volume is multiplied with the dry or wet gain first, and that with the sample.
    ///
    /// The state has 80 bytes: the left volume of the last eight samples (upper halves, lower halves), the right one's, the left target
    /// (16 bits) and rate (32 bits), the right ones, and the dry and wet gains.
    fn cmd_envmixer<B: HleBus>(
        &mut self,
        flags: u8,
        state_addr: u32,
        bus: &mut B,
        envelope: Envelope,
    ) {
        let aux = (flags & A_AUX) != 0
            || matches!(envelope, Envelope::StepNAudio | Envelope::StepSurround);
        let turn =
            |gain: i16| if envelope == Envelope::StepSurround { -(i32::from(gain) & 1) } else { 0 };
        let mut raw = [0u8; 80];
        let (mut left, mut right, dry, wet);
        let fresh = (flags & A_INIT) != 0;
        if fresh {
            left = Ramp::start(self.vol_left, self.vol_tgt_left, self.vol_rate_left, envelope);
            right = Ramp::start(self.vol_right, self.vol_tgt_right, self.vol_rate_right, envelope);
            (dry, wet) = (self.vol_dry, self.vol_wet);
        } else {
            bus.rdram_read(state_addr, &mut raw);
            let half = |at: usize| i16::from_be_bytes([raw[at], raw[at + 1]]);
            let ramp = |lanes: usize, rest: usize| Ramp {
                lanes: std::array::from_fn(|k| {
                    (i32::from(half(lanes + k * 2)) << 16)
                        | i32::from(half(lanes + 16 + k * 2) as u16)
                }),
                target: i32::from(half(rest)),
                rate: (u32::from(half(rest + 2) as u16) << 16) | u32::from(half(rest + 4) as u16),
                envelope,
            };
            left = ramp(0, 64);
            right = ramp(32, 70);
            (dry, wet) = (half(76), half(78));
        }

        // At least two times eight samples are done
        let groups = usize::from(self.count).div_ceil(16).max(2);
        let mut at = 0;
        let [in_b, dry_l, dry_r, wet_l, wet_r] =
            [self.in_buf, self.out_buf, self.dry_right, self.wet_left, self.wet_right]
                .map(|b| usize::from(b) & 0xFFFE);
        for group in 0..groups {
            if group > 0 || !fresh {
                left.next();
                right.next();
            }
            let from = get8(&self.buf, in_b + at);
            let mut into = |to: usize, gains: Eight, turn: i32| {
                let mut now = get8(&self.buf, to + at);
                for k in 0..8 {
                    now[k] = mix(now[k], from[k] ^ turn, gains[k]);
                }
                put8(&mut self.buf, to + at, now);
            };
            into(dry_l, left.times(i32::from(dry)), turn(dry));
            into(dry_r, right.times(i32::from(dry)), turn(wet));
            if aux {
                into(wet_l, left.times(i32::from(wet)), turn(dry));
                into(wet_r, right.times(i32::from(wet)), turn(wet));
            }
            at += 16;
        }

        let mut save = |at: usize, v: i32| {
            raw[at..at + 2].copy_from_slice(&(v as i16).to_be_bytes());
        };
        for (ramp, lanes, rest) in [(&left, 0, 64), (&right, 32, 70)] {
            for (k, lane) in ramp.lanes.iter().enumerate() {
                save(lanes + k * 2, lane >> 16);
                save(lanes + 16 + k * 2, *lane);
            }
            save(rest, ramp.target);
            save(rest + 2, (ramp.rate >> 16) as i32);
            save(rest + 4, ramp.rate as i32);
        }
        save(76, i32::from(dry));
        save(78, i32::from(wet));
        bus.rdram_write(state_addr, &raw);
    }

    /// `A_MIXER`: adds a buffer times a gain to another one.
    fn cmd_mixer(&mut self, w0: u32, w1: u32, bytes: usize) {
        let gain = i32::from((w0 & 0xFFFF) as i16);
        let mut from = ((w1 >> 16) & 0xFFFE) as usize;
        let mut to = (w1 & 0xFFFE) as usize;
        for _ in 0..bytes.div_ceil(16) {
            let a = get8(&self.buf, from);
            let mut b = get8(&self.buf, to);
            for k in 0..8 {
                b[k] = mix(b[k], a[k], gain);
            }
            put8(&mut self.buf, to, b);
            from += 16;
            to += 16;
        }
    }

    fn cmd_interleave(&mut self, w1: u32) {
        let left_b = ((w1 >> 16) & 0xFFFF) as usize;
        let right_b = (w1 & 0xFFFF) as usize;
        let out_b = usize::from(self.out_buf);
        let samples = usize::from(self.count).next_multiple_of(16) / 2;
        // Copy left/right to reusable scratch in case out_buf overlaps either source.
        self.interleave_scratch.clear();
        self.interleave_scratch.reserve(samples * 2);
        for i in 0..samples {
            self.interleave_scratch.push(self.read_i16(left_b + i * 2));
            self.interleave_scratch.push(self.read_i16(right_b + i * 2));
        }
        let out_off = out_b & 0xFFFE;
        if out_off + self.interleave_scratch.len() * 2 <= self.buf.len() {
            let dst = &mut self.buf[out_off..out_off + self.interleave_scratch.len() * 2];
            for (chunk, &s) in dst.as_chunks_mut::<2>().0.iter_mut().zip(&self.interleave_scratch) {
                *chunk = s.to_be_bytes();
            }
        } else {
            for i in 0..self.interleave_scratch.len() {
                let s = self.interleave_scratch[i];
                self.write_i16(out_b + i * 2, s);
            }
        }
    }

    /// `A_POLEF`: a filter with two poles, eight samples at once, with the first two rows of the table that `A_LOADADPCM` loaded. The second
    /// row times the gain is what the samples before one in the eight add to it. The state is the last 4 samples.
    fn cmd_polef<B: HleBus>(&mut self, w0: u32, w1: u32, bus: &mut B) {
        let flags = ((w0 >> 16) & 0xFF) as u8;
        let gain = i64::from((w0 & 0xFFFF) as i16);
        // Four times the gain is what goes with the table, and only its lower 16 bits
        let part = i64::from((w0 << 2) & 0xFFFF);
        let state_addr = self.seg_addr(w1);
        let mut state = [0u8; 8];
        if (flags & A_INIT) == 0 {
            bus.rdram_read(state_addr, &mut state);
        }
        let last = |at: usize| i64::from(i16::from_be_bytes([state[at], state[at + 1]]));
        let (mut l1, mut l2) = (last(4), last(6));
        let first: [i64; 8] = std::array::from_fn(|j| i64::from(self.adpcm_table[j]));
        let second: [i64; 8] = std::array::from_fn(|j| i64::from(self.adpcm_table[8 + j]));
        let scaled = second.map(|tap| (tap * part) >> 16);
        let (mut from, mut to) = (usize::from(self.in_buf), usize::from(self.out_buf));
        for _ in 0..usize::from(self.count).div_ceil(16).max(1) {
            let x = get8(&self.buf, from).map(i64::from);
            let y: Eight = std::array::from_fn(|j| {
                let mut sum = first[j] * l1 + second[j] * l2 + gain * x[j];
                for k in 0..j {
                    sum += scaled[j - 1 - k] * x[k];
                }
                (sum >> 14).clamp(-32768, 32767) as i32
            });
            put8(&mut self.buf, to, y);
            (l1, l2) = (i64::from(y[6]), i64::from(y[7]));
            for (raw, v) in state.as_chunks_mut::<2>().0.iter_mut().zip(&y[4..]) {
                *raw = (*v as i16).to_be_bytes();
            }
            from += 16;
            to += 16;
        }
        bus.rdram_write(state_addr, &state);
    }

    /// EAD `A_ADDMIXER` (`0x04`): adds a buffer to another one, 32 samples at once.
    fn cmd_addmixer(&mut self, w0: u32, w1: u32) {
        let count = (((w0 >> 16) & 0xFF) as usize) << 4;
        let mut from = ((w1 >> 16) & 0xFFFE) as usize;
        let mut to = (w1 & 0xFFFE) as usize;
        for _ in 0..count.next_multiple_of(64) / 16 {
            let (a, b) = (get8(&self.buf, from), get8(&self.buf, to));
            put8(&mut self.buf, to, std::array::from_fn(|k| a[k] + b[k]));
            from += 16;
            to += 16;
        }
    }

    /// EAD `A_RESAMPLE_ZOH` (`0x06`): takes the sample at or before each position. The position that it starts at has 17 bits below the
    /// point, of which the command gives the upper 16.
    fn cmd_resample_zoh(&mut self, w0: u32, w1: u32) {
        let pitch = (w0 & 0xFFFF) << 1;
        let mut accum = (w1 & 0xFFFF) >> 1;
        let from = usize::from(self.in_buf);
        let mut to = usize::from(self.out_buf);
        for _ in 0..usize::from(self.count).div_ceil(16) {
            let eight = std::array::from_fn(|_| {
                let sample = self.read_i16(from + (accum >> 16) as usize * 2);
                accum = accum.wrapping_add(pitch);
                i32::from(sample)
            });
            put8(&mut self.buf, to, eight);
            to += 16;
        }
    }

    /// EAD `A_FILTER` (`0x07` in later EAD microcodes): eight taps, each the mean of the command's and of the last run's. The state has the
    /// last 8 samples of the input, and the taps. In 1080 Snowboarding's (`plain`), the taps are the command's, and the state has none.
    fn cmd_filter<B: HleBus>(&mut self, w0: u32, w1: u32, bus: &mut B, plain: bool) {
        let flags = ((w0 >> 16) & 0xFF) as u8;
        let addr = self.seg_addr(w1);
        if flags == 2 {
            self.ead_filter_count = (w0 & 0xFFFF) as u16;
            let mut raw = [0u8; 16];
            bus.rdram_read(addr, &mut raw);
            for (tap, raw) in self.ead_filter_taps.iter_mut().zip(raw.as_chunks::<2>().0) {
                *tap = i16::from_be_bytes(*raw);
            }
            return;
        }
        let mut state = [0u8; 32];
        if (flags & A_INIT) == 0 {
            bus.rdram_read(addr, &mut state);
        }
        let mut at = (w0 & 0xFFFF) as usize;
        let sample = |b: &[u8; 2]| i32::from(i16::from_be_bytes(*b));
        // The eight samples before the ones that are filtered, and those
        let mut window = [0i32; 16];
        for (to, raw) in window.iter_mut().zip(state[..16].as_chunks::<2>().0) {
            *to = sample(raw);
        }
        let taps: Eight = std::array::from_fn(|k| {
            let now = i32::from(self.ead_filter_taps[k]);
            if plain { now } else { (sample(&state.as_chunks::<2>().0[8 + k]) + now + 1) >> 1 }
        });
        for _ in 0..usize::from(self.ead_filter_count).div_ceil(16) {
            window[8..].copy_from_slice(&get8(&self.buf, at));
            let eight = std::array::from_fn(|i| {
                let sum: i64 = (0..8).map(|k| i64::from(window[8 + i - k] * taps[k])).sum();
                ((sum + 0x4000) >> 15).clamp(-32768, 32767) as i32
            });
            put8(&mut self.buf, at, eight);
            window.copy_within(8.., 0);
            at += 16;
        }
        for (raw, v) in state.as_chunks_mut::<2>().0.iter_mut().zip(window[..8].iter().chain(&taps))
        {
            *raw = (*v as i16).to_be_bytes();
        }
        bus.rdram_write(addr, &state[..if plain { 16 } else { 32 }]);
    }

    /// EAD `A_DUPLICATE` (`0x09`): repeats a 128-byte DMEM block `count` times.
    fn cmd_duplicate(&mut self, w0: u32, w1: u32) {
        let count = ((w0 >> 16) & 0xFF) as usize;
        let src = (w0 & 0xFFFF) as usize;
        let dst = ((w1 >> 16) & 0xFFFF) as usize;
        if count == 0 || src + 128 > self.buf.len() {
            return;
        }
        let mut block = [0u8; 128];
        block.copy_from_slice(&self.buf[src..src + 128]);
        for i in 0..count {
            let off = dst + i * 128;
            if off + 128 > self.buf.len() {
                break;
            }
            self.buf[off..off + 128].copy_from_slice(&block);
        }
    }

    /// EAD `A_HILOGAIN` (`0x0E`): scales a buffer by `gain / 16` (`gain = 0x10` is 1.0x), 16 samples at once.
    fn cmd_hilogain(&mut self, w0: u32, w1: u32) {
        let gain = i32::from(((w0 >> 16) & 0xFF) as u8);
        let mut at = ((w1 >> 16) & 0xFFFF) as usize;
        for _ in 0..((w0 & 0xFFFF) as usize).next_multiple_of(32) / 16 {
            let eight = get8(&self.buf, at).map(|s| (s * gain) >> 4);
            put8(&mut self.buf, at, eight);
            at += 16;
        }
    }

    /// EAD `A_INTERL` (`0x11`): takes every second `i16` sample (2:1 de-interleave / decimation).
    fn cmd_interl(&mut self, w0: u32, w1: u32) {
        let samples = ((w0 & 0xFFFF) as usize).next_multiple_of(8);
        let in_b = ((w1 >> 16) & 0xFFFF) as usize;
        let out_b = (w1 & 0xFFFF) as usize;
        self.interleave_scratch.clear();
        self.interleave_scratch.reserve(samples);
        for i in 0..samples {
            self.interleave_scratch.push(self.read_i16(in_b + i * 4));
        }
        let out_off = out_b & 0xFFFE;
        if out_off + samples * 2 <= self.buf.len() {
            let dst = &mut self.buf[out_off..out_off + samples * 2];
            for (chunk, &s) in dst.as_chunks_mut::<2>().0.iter_mut().zip(&self.interleave_scratch) {
                *chunk = s.to_be_bytes();
            }
        } else {
            for i in 0..samples {
                let s = self.interleave_scratch[i];
                self.write_i16(out_b + i * 2, s);
            }
        }
    }

    /// EAD `A_ENVMIXER` (`0x13`): mixes a buffer into the two dry ones, and that times the reverb's gain into the two wet ones. The volumes
    /// and the reverb's gain step every eight samples, and `at_once` samples are done at once. Flags 2 and 1 turn the left and the right one over, and flag 0x10 swaps
    /// the wet ones.
    fn cmd_ead_envmixer(&mut self, w0: u32, w1: u32, at_once: usize) {
        let from = (((w0 >> 16) & 0xFF) as usize) << 4;
        let samples = ((w0 >> 8) & 0xFF) as usize;
        let [mut dry_l, mut dry_r, mut wet_l, mut wet_r] =
            w1.to_be_bytes().map(|at| usize::from(at) << 4);
        if (w0 & 0x10) != 0 {
            (wet_l, wet_r) = (wet_r, wet_l);
        }
        let turn = |flag: u32| if (w0 & flag) == 0 { 0 } else { -1 };
        let (mut vol_l, mut vol_r) = (self.ead_env_vol_l, self.ead_env_vol_r);
        let mut wet = self.ead_env_reverb;
        for group in 0..samples.next_multiple_of(at_once) / 8 {
            let x = get8(&self.buf, from + group * 16);
            for (vol, turn, dry, wet_to) in
                [(vol_l, turn(2), &mut dry_l, &mut wet_l), (vol_r, turn(1), &mut dry_r, &mut wet_r)]
            {
                let mut now = get8(&self.buf, *dry);
                let mut side = [0; 8];
                for k in 0..8 {
                    side[k] = ((i64::from(x[k]) * i64::from(vol)) >> 16) as i32 ^ turn;
                    now[k] += side[k];
                }
                put8(&mut self.buf, *dry, now);
                let mut now = get8(&self.buf, *wet_to);
                for k in 0..8 {
                    now[k] += ((i64::from(side[k]) * i64::from(wet)) >> 16) as i32;
                }
                put8(&mut self.buf, *wet_to, now);
                *dry += 16;
                *wet_to += 16;
            }
            vol_l = vol_l.wrapping_add_signed(self.ead_env_ramp_l);
            vol_r = vol_r.wrapping_add_signed(self.ead_env_ramp_r);
            wet = wet.wrapping_add_signed(self.ead_env_ramp_reverb);
        }
    }
}

/// Whether each microcode of this kind has the command.
fn known(kind: UcodeKind, op: u8) -> bool {
    match kind {
        UcodeKind::AudioAbi1 | UcodeKind::AudioAbi1Linear => op <= 0x0F,
        UcodeKind::AudioAbi2 | UcodeKind::AudioAbi2Surround => {
            op <= 0x0F && op != 0x07 && op != 0x08
        }
        UcodeKind::AudioEad
        | UcodeKind::AudioEad1080
        | UcodeKind::AudioEadMiddle
        | UcodeKind::AudioEadEarly => op <= 0x16 && op != 0x03 && op != 0x10,
        _ => false,
    }
}

/// Executes the command list of an audio task (`OSTask.type == 2`). Returns `false`, with nothing changed, for a list that has a command
/// which this kind of microcode is not known to have.
pub fn run<B: HleBus>(kind: UcodeKind, state: &mut AudioState, task: &OsTask, bus: &mut B) -> bool {
    let list_addr = task.data_ptr & 0x00FF_FFFF;
    let cmd_count = (task.data_size / 8) as usize;
    if cmd_count == 0 || cmd_count > 4096 {
        return false;
    }
    let mut list = std::mem::take(&mut state.cmd_scratch);
    list.resize(cmd_count * 8, 0);
    bus.rdram_read(list_addr, &mut list);
    let handled =
        state.read_filter(task, bus) && list.as_chunks::<8>().0.iter().all(|c| known(kind, c[0]));
    if handled {
        state.segments = [0; 16];
        for c in list.as_chunks::<8>().0 {
            state.step(kind, u64::from_be_bytes(*c), bus);
        }
    }
    state.cmd_scratch = list;
    handled
}

impl AudioState {
    /// What the commands' DMEM addresses lead to.
    #[must_use]
    pub fn scratch(&self) -> &[u8] {
        &self.buf[..]
    }

    /// The same, for tools that give it a content.
    pub fn scratch_mut(&mut self) -> &mut [u8] {
        &mut self.buf[..]
    }

    /// Takes what the commands need from the microcode's data. `false` when it does not have it.
    pub fn prepare<B: HleBus>(&mut self, task: &OsTask, bus: &mut B) -> bool {
        self.read_filter(task, bus)
    }

    /// Does one command of a list, for a microcode of this kind.
    pub fn step<B: HleBus>(&mut self, kind: UcodeKind, command: u64, bus: &mut B) {
        let (w0, w1) = ((command >> 32) as u32, command as u32);
        match kind {
            UcodeKind::AudioAbi1 => self.step_abi1(w0, w1, bus, Envelope::Factor),
            UcodeKind::AudioAbi1Linear => self.step_abi1(w0, w1, bus, Envelope::Step),
            UcodeKind::AudioAbi2 => self.step_abi2(w0, w1, bus, Envelope::StepNAudio),
            UcodeKind::AudioAbi2Surround => self.step_abi2(w0, w1, bus, Envelope::StepSurround),
            UcodeKind::AudioEad
            | UcodeKind::AudioEad1080
            | UcodeKind::AudioEadMiddle
            | UcodeKind::AudioEadEarly => {
                self.step_ead(kind, w0, w1, bus);
            }
            _ => {}
        }
    }

    /// ABI 1 (`aspMain`). Its `A_ENVMIXER` has rates that are factors, or that are added (`f445f9aa`: Blast Corps, Diddy Kong Racing).
    fn step_abi1<B: HleBus>(&mut self, w0: u32, w1: u32, bus: &mut B, envelope: Envelope) {
        match (w0 >> 24) as u8 {
            0x00 => {} // A_SPNOOP
            0x01 => self.cmd_adpcm((w0 >> 16) as u8, self.seg_addr(w1), bus, false),
            0x02 => self.cmd_clearbuff(w0, w1),
            0x03 => {
                let flags = ((w0 >> 16) & 0xFF) as u8;
                self.cmd_envmixer(flags, self.seg_addr(w1), bus, envelope);
            }
            0x04 => self.dma_read(
                usize::from(self.in_buf),
                self.seg_addr(w1),
                usize::from(self.count),
                bus,
            ),
            0x05 => self.cmd_resample(w0, w1, bus, false),
            0x06 => self.dma_write(
                usize::from(self.out_buf),
                self.seg_addr(w1),
                usize::from(self.count),
                bus,
            ),
            0x07 => {
                let seg = ((w1 >> 24) & 0x0F) as usize;
                self.segments[seg] = w1 & 0x00FF_FFFF;
            }
            0x08 => {
                let flags = ((w0 >> 16) & 0xFF) as u8;
                if (flags & A_AUX) != 0 {
                    self.dry_right = (w0 & 0xFFFF) as u16;
                    self.wet_left = ((w1 >> 16) & 0xFFFF) as u16;
                    self.wet_right = (w1 & 0xFFFF) as u16;
                } else {
                    self.in_buf = (w0 & 0xFFFF) as u16;
                    self.out_buf = ((w1 >> 16) & 0xFFFF) as u16;
                    self.count = (w1 & 0xFFFF) as u16;
                }
            }
            0x09 => self.cmd_setvol(w0, w1),
            0x0A => self.cmd_dmemmove(w0, w1),
            0x0B => self.cmd_loadadpcm(w0, w1, bus),
            // 16 samples at once
            0x0C => self.cmd_mixer(w0, w1, usize::from(self.count).next_multiple_of(32)),
            0x0D => self.cmd_interleave(w1),
            0x0E => self.cmd_polef(w0, w1, bus),
            0x0F => self.loop_addr = self.seg_addr(w1),
            _ => {}
        }
    }

    /// ABI 2 (`n_aspMain` / N-Audio `n_abi.h`).
    ///
    /// N-Audio processes fixed 184-sample (`0x170`-byte) mono buffers with fixed DMEM slots (`N_AL_DECODER_IN = 0x0000`,
    /// `N_AL_MAIN_L = 0x04e0`, `N_AL_MAIN_R = 0x0650`, `N_AL_AUX_L = 0x07c0`, `N_AL_AUX_R = 0x0930`), and has no `A_SETBUFF` and
    /// `A_SEGMENT`.
    fn step_abi2<B: HleBus>(&mut self, w0: u32, w1: u32, bus: &mut B, envelope: Envelope) {
        const N_FRAME_BYTES: u16 = 0x0170; // 184 mono 16-bit samples
        const N_MAIN_L: u16 = 0x04E0;
        const N_MAIN_R: u16 = 0x0650;
        const N_AUX_L: u16 = 0x07C0;
        const N_AUX_R: u16 = 0x0930;

        match (w0 >> 24) as u8 {
            0x00 => {} // A_SPNOOP
            0x01 => {
                // n_aADPCMdec: w0 = (op<<24) | state_addr; w1 = (flags<<28) | (count<<16) | (in_off<<12) | out_dmem
                let flags = ((w1 >> 28) & 0x0F) as u8;
                let count = ((w1 >> 16) & 0x0FFF) as u16;
                let in_off = ((w1 >> 12) & 0x000F) as u16;
                let out_dmem = (w1 & 0x0FFF) as u16;
                let state_addr = w0 & 0x00FF_FFFF;
                self.in_buf = in_off;
                self.out_buf = out_dmem;
                self.count = count;
                self.cmd_adpcm(flags, state_addr, bus, false);
            }
            0x02 => self.cmd_clearbuff(w0, w1),
            0x03 => {
                // n_aEnvMixer: linear per-8-sample volume ramp into MAIN_L/R + AUX_L/R (184 samples).
                let flags = ((w0 >> 16) & 0xFF) as u8;
                let state_addr = w1 & 0x00FF_FFFF;
                self.in_buf = 0x0000;
                self.out_buf = N_MAIN_L;
                self.dry_right = N_MAIN_R;
                self.wet_left = N_AUX_L;
                self.wet_right = N_AUX_R;
                self.count = N_FRAME_BYTES;
                if (flags & A_INIT) != 0 {
                    self.vol_right = (w0 & 0xFFFF) as i16;
                }
                self.cmd_envmixer(flags, state_addr, bus, envelope);
            }
            0x04 => {
                // n_aLoadBuffer: w0 = (op<<24) | (count<<12) | dmem; w1 = dram
                let count = ((w0 >> 12) & 0x0FFF) as usize;
                let dst = (w0 & 0x0FFF) as usize;
                self.dma_read(dst, w1 & 0x00FF_FFFF, count, bus);
            }
            0x05 => {
                // n_aResample: w0 = (op<<24) | state_addr; w1 = (flags<<30) | (pitch<<14) | (in_dmem<<2) | out_sel
                // where `pitch` is 16-bit (0x8000 = 1.0x), `in_dmem` is the 12-bit DMEM byte offset, and
                // bit 0 (`out_sel`) selects `N_AL_TEMP_0` (`0x0170`) instead of `0x0000` (used by reverb).
                let state_addr = w0 & 0x00FF_FFFF;
                let flags = ((w1 >> 30) & 0x03) as u8;
                let pitch = (w1 >> 14) & 0xFFFF;
                let in_dmem = ((w1 & 0x3FFF) >> 2) as usize;
                let out_dmem = if (w1 & 1) != 0 { 0x0170u16 } else { 0x0000u16 };
                self.in_buf = in_dmem as u16;
                self.out_buf = out_dmem;
                self.count = N_FRAME_BYTES;
                self.cmd_resample((u32::from(flags) << 16) | pitch, state_addr, bus, true);
            }
            0x06 => {
                // n_aSaveBuffer: w0 = (op<<24) | (count<<12) | dmem; w1 = dram
                let count = ((w0 >> 12) & 0x0FFF) as usize;
                let src = (w0 & 0x0FFF) as usize;
                self.dma_write(src, w1 & 0x00FF_FFFF, count, bus);
            }
            0x09 => {
                // n_aSetVolume:
                //   flags=0x00: left ramp target & signed 16.16 rate
                //   flags=0x04: right ramp target & signed 16.16 rate
                //   flags=0x06: initial left vol + dry/wet gains
                let flags = ((w0 >> 16) & 0xFF) as u8;
                match flags {
                    0x00 => {
                        self.vol_tgt_left = (w0 & 0xFFFF) as i16;
                        self.vol_rate_left = w1;
                    }
                    0x04 => {
                        self.vol_tgt_right = (w0 & 0xFFFF) as i16;
                        self.vol_rate_right = w1;
                    }
                    0x06 => {
                        self.vol_left = (w0 & 0xFFFF) as i16;
                        self.vol_dry = ((w1 >> 16) & 0xFFFF) as i16;
                        self.vol_wet = (w1 & 0xFFFF) as i16;
                    }
                    _ => self.cmd_setvol(w0, w1),
                }
            }
            0x0A => self.cmd_dmemmove(w0, w1),
            0x0B => self.cmd_loadadpcm(w0, w1, bus),
            0x0C => {
                // n_aMix: fixed 184-sample block unless count byte (w0[23..16]) is non-zero.
                let cnt_hi = ((w0 >> 16) & 0xFF) as u16;
                self.count = if cnt_hi == 0 { N_FRAME_BYTES } else { cnt_hi << 4 };
                self.cmd_mixer(w0, w1, usize::from(self.count));
            }
            0x0D => {
                // n_aInterleave: interleaves MAIN_L (0x04e0) and MAIN_R (0x0650) into 0x0000.
                self.out_buf = 0x0000;
                self.count = N_FRAME_BYTES;
                self.cmd_interleave((u32::from(N_MAIN_L) << 16) | u32::from(N_MAIN_R));
            }
            0x0E => {
                // n_aPoleFilter is a no-op in standard retail `n_aspMain` (verified against LLE
                // RDRAM across Banjo-Kazooie, Army Men, BattleTanx, and Sesame Street).
            }
            0x0F => self.loop_addr = w1 & 0x00FF_FFFF,
            _ => {}
        }
    }

    /// Nintendo EAD's audio ABI. In the early ones (Mario Kart 64, Star Fox 64), `0x07` is `A_SEGMENT` and `0x0D` takes its output and count
    /// from `A_SETBUFF`. In the later ones (1080 Snowboarding, F-Zero X, Ocarina of Time, Majora's Mask, Yoshi's Story, Pokemon Stadium 2), `0x07` is `A_FILTER`
    /// and `0x0D` has them itself.
    fn step_ead<B: HleBus>(&mut self, kind: UcodeKind, w0: u32, w1: u32, bus: &mut B) {
        let early = !matches!(kind, UcodeKind::AudioEad | UcodeKind::AudioEad1080);
        // Mario Kart 64's alone has the longer state of the resampler, and envelopes of 8 samples at once
        let first = kind == UcodeKind::AudioEadEarly;
        match (w0 >> 24) as u8 {
            0x00 => {} // A_SPNOOP
            0x01 => {
                let flags = ((w0 >> 16) & 0xFF) as u8;
                let two_bits = !early && (flags & 0x04) != 0;
                self.cmd_adpcm(flags, self.seg_addr(w1), bus, two_bits);
            }
            0x02 => self.cmd_clearbuff(w0, w1),
            0x04 => self.cmd_addmixer(w0, w1),
            0x05 => self.cmd_resample(w0, w1, bus, !first),
            0x06 => self.cmd_resample_zoh(w0, w1),
            0x07 => {
                if early {
                    let seg = ((w1 >> 24) & 0x0F) as usize;
                    self.segments[seg] = w1 & 0x00FF_FFFF;
                } else {
                    self.cmd_filter(w0, w1, bus, kind == UcodeKind::AudioEad1080);
                }
            }
            0x08 => {
                self.in_buf = (w0 & 0xFFFF) as u16;
                self.out_buf = ((w1 >> 16) & 0xFFFF) as u16;
                self.count = (w1 & 0xFFFF) as u16;
            }
            0x09 => self.cmd_duplicate(w0, w1),
            0x0A => self.cmd_dmemmove(w0, w1),
            0x0B => self.cmd_loadadpcm(w0, w1, bus),
            0x0C => {
                self.count = (((w0 >> 16) & 0xFF) as u16) << 4;
                self.cmd_mixer(w0, w1, usize::from(self.count).next_multiple_of(32));
            }
            0x0D => {
                if !early {
                    self.count = (((w0 >> 16) & 0xFF) as u16) << 4;
                    self.out_buf = (w0 & 0xFFFF) as u16;
                }
                self.cmd_interleave(w1);
            }
            0x0E => self.cmd_hilogain(w0, w1),
            0x0F => self.loop_addr = self.seg_addr(w1),
            0x11 => self.cmd_interl(w0, w1),
            0x12 => {
                self.ead_env_reverb = ((w0 >> 8) & 0xFF00) as u16;
                self.ead_env_ramp_reverb = if first { 0 } else { (w0 & 0xFFFF) as i16 };
                self.ead_env_ramp_l = ((w1 >> 16) & 0xFFFF) as i16;
                self.ead_env_ramp_r = (w1 & 0xFFFF) as i16;
            }
            // The early ones know no swap
            0x13 => self.cmd_ead_envmixer(
                if early { w0 & !0x10 } else { w0 },
                w1,
                if first { 8 } else { 16 },
            ),
            0x14 => {
                let count = (((w0 >> 16) & 0xFF) as usize) << 4;
                let dst = (w0 & 0xFFFF) as usize;
                self.dma_read(dst, self.seg_addr(w1), count, bus);
            }
            0x15 => {
                let count = (((w0 >> 16) & 0xFF) as usize) << 4;
                let src = (w0 & 0xFFFF) as usize;
                self.dma_write(src, self.seg_addr(w1), count, bus);
            }
            0x16 => {
                self.ead_env_vol_l = ((w1 >> 16) & 0xFFFF) as u16;
                self.ead_env_vol_r = (w1 & 0xFFFF) as u16;
            }
            _ => {}
        }
    }
}

/// A filter of our own in the shape of a microcode's: a straight line between the second and the third sample.
#[cfg(test)]
pub(crate) fn straight_filter() -> [u8; 512] {
    let mut raw = [0u8; 512];
    for row in 0..64u16 {
        let at = usize::from(row) * 8;
        raw[at + 2..at + 4].copy_from_slice(&((63 - row) * 520).to_be_bytes());
        raw[at + 4..at + 6].copy_from_slice(&(row * 520).to_be_bytes());
    }
    raw
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockAudioBus {
        ram: Vec<u8>,
    }

    impl MockAudioBus {
        fn new() -> Self {
            let mut ram = vec![0; 0x10000];
            ram[0x8000..0x8200].copy_from_slice(&straight_filter());
            Self { ram }
        }
        /// Runs a list of commands from 0x1000.
        fn run(&mut self, kind: UcodeKind, list: &[u64]) {
            for (i, command) in list.iter().enumerate() {
                self.write_u64(0x1000 + i * 8, *command);
            }
            assert!(run(kind, &mut AudioState::default(), &task(list.len()), self));
        }
        fn put(&mut self, addr: usize, values: &[i16]) {
            for (i, v) in values.iter().enumerate() {
                self.write_i16(addr + i * 2, *v);
            }
        }
        fn get<const N: usize>(&self, addr: usize) -> [i16; N] {
            std::array::from_fn(|i| self.read_i16(addr + i * 2))
        }
        fn write_u64(&mut self, addr: usize, v: u64) {
            self.ram[addr..addr + 8].copy_from_slice(&v.to_be_bytes());
        }
        fn write_i16(&mut self, addr: usize, v: i16) {
            self.ram[addr..addr + 2].copy_from_slice(&v.to_be_bytes());
        }
        fn read_i16(&self, addr: usize) -> i16 {
            i16::from_be_bytes([self.ram[addr], self.ram[addr + 1]])
        }
    }

    fn task(commands: usize) -> OsTask {
        OsTask {
            task_type: 2,
            data_ptr: 0x1000,
            data_size: commands as u32 * 8,
            ucode_data: 0x8000,
            ucode_data_size: 0x200,
            ..OsTask::default()
        }
    }

    impl HleBus for MockAudioBus {
        fn rdram_read(&mut self, addr: u32, dst: &mut [u8]) {
            let s = (addr & 0x00FF_FFFF) as usize;
            let e = (s + dst.len()).min(self.ram.len());
            if s < e {
                dst[..e - s].copy_from_slice(&self.ram[s..e]);
            }
        }
        fn rdram_write(&mut self, addr: u32, src: &[u8]) {
            let s = (addr & 0x00FF_FFFF) as usize;
            let e = (s + src.len()).min(self.ram.len());
            if s < e {
                self.ram[s..e].copy_from_slice(&src[..e - s]);
            }
        }
        fn emit_rdp(&mut self, _words: &[u64]) {}
        fn rdp_full_sync(&mut self) {}
    }

    #[test]
    fn abi1_envmixer_reads_real_n64_80_byte_state_without_right_channel_corruption() {
        let mut bus = MockAudioBus::new();
        // 8 constant input samples = 10000 at RDRAM 0x2000.
        for i in 0..8 {
            bus.write_i16(0x2000 + i * 2, 10000);
        }
        // Populate real N64 80-byte ENVMIX_STATE at 0x3000:
        //   [ 0..16] left_int  = 0x4000 (0.5x)
        //   [16..32] left_frac = 0xE91E (negative as i16, must NOT be misread as right volume!)
        //   [32..48] right_int = 0x4000 (0.5x)
        //   [48..64] right_frac = 0x0000
        //   [64..66] tgt_l = 0x4000, [66..70] rate_l = 0x0001_0000 (1.0x)
        //   [70..72] tgt_r = 0x4000, [72..76] rate_r = 0x0001_0000 (1.0x)
        //   [76..78] dry = 0x7FFF, [78..80] wet = 0x1900
        for lane in 0..8 {
            bus.write_i16(0x3000 + lane * 2, 0x4000);
            bus.write_i16(0x3010 + lane * 2, 0xE91Eu16 as i16);
            bus.write_i16(0x3020 + lane * 2, 0x4000);
            bus.write_i16(0x3030 + lane * 2, 0x0000);
        }
        bus.write_i16(0x3040, 0x4000);
        bus.ram[0x3042..0x3046].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        bus.write_i16(0x3046, 0x4000);
        bus.ram[0x3048..0x304C].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        bus.write_i16(0x304C, 0x7FFF);
        bus.write_i16(0x304E, 0x1900);

        // ABI 1 command list at 0x1000:
        // Load 16 bytes into dmem 0x0100, clear dry_l/dry_r, run A_ENVMIXER(flags=0, state=0x3000), save dry_l/dry_r.
        bus.write_u64(0x1000, 0x0800_0100_0200_0010); // A_SETBUFF in=0x100, out=0x200, count=16
        bus.write_u64(0x1008, 0x0400_0000_0000_2000); // A_LOADBUFF 0x2000 -> 0x100
        bus.write_u64(0x1010, 0x0808_0300_0400_0500); // A_SETBUFF(A_AUX) dry_r=0x300, wet_l=0x400, wet_r=0x500
        bus.write_u64(0x1018, 0x0300_0000_0000_3000); // A_ENVMIXER flags=0 (continuation), state=0x3000
        bus.write_u64(0x1020, 0x0800_0000_0200_0010); // A_SETBUFF out=0x200, count=16
        bus.write_u64(0x1028, 0x0600_0000_0000_4000); // A_SAVEBUFF -> 0x4000 (dry_l)
        bus.write_u64(0x1030, 0x0800_0000_0300_0010); // A_SETBUFF out=0x300, count=16
        bus.write_u64(0x1038, 0x0600_0000_0000_4100); // A_SAVEBUFF -> 0x4100 (dry_r)

        let task = task(8);
        let mut st = AudioState::default();
        assert!(run(UcodeKind::AudioAbi1, &mut st, &task, &mut bus));

        let dry_l = bus.read_i16(0x4000);
        let dry_r = bus.read_i16(0x4100);
        assert!((dry_l - 5000).abs() <= 2, "expected dry_l ~5000, got {dry_l}");
        assert!((dry_r - 5000).abs() <= 2, "expected dry_r ~5000, got {dry_r}");
        // Verify saved state preserves real dry/wet at bytes 76..80 without magic-tag corruption.
        assert_eq!(bus.read_i16(0x304C), 0x7FFF);
        assert_eq!(bus.read_i16(0x304E), 0x1900);
    }

    #[test]
    fn abi1_polef_uses_q14_table_and_8_byte_state() {
        let mut bus = MockAudioBus::new();
        // Q14 pole filter: a = 0.5 -> p0 = 0, p1 = [8192, 4096, ...], gain = 0x2000 (0.5 * 16384).
        let p1: [i16; 8] = [8192, 4096, 2048, 1024, 512, 256, 128, 64];
        for (j, &c) in p1.iter().enumerate() {
            bus.write_i16(0x2110 + j * 2, c);
        }
        // Pre-seed 8-byte POLEF_STATE at 0x2200 with steady-state 1000, plus sentinel 0x1234 at byte 8.
        for j in 0..4 {
            bus.write_i16(0x2200 + j * 2, 1000);
        }
        bus.write_i16(0x2208, 0x1234);
        // Constant DC input = 1000 (8 samples = 16 bytes) at 0x2000.
        for j in 0..8 {
            bus.write_i16(0x2000 + j * 2, 1000);
        }

        bus.write_u64(0x1000, 0x0B00_0020_0000_2100); // A_LOADADPCM(32, 0x2100)
        bus.write_u64(0x1008, 0x0800_0100_0100_0010); // A_SETBUFF in=0x100, out=0x100, count=16
        bus.write_u64(0x1010, 0x0400_0000_0000_2000); // A_LOADBUFF 0x2000 -> 0x100
        bus.write_u64(0x1018, 0x0E00_2000_0000_2200); // A_POLEF flags=0, gain=0x2000, state=0x2200
        bus.write_u64(0x1020, 0x0600_0000_0000_3000); // A_SAVEBUFF -> 0x3000

        let task = task(5);
        let mut st = AudioState::default();
        assert!(run(UcodeKind::AudioAbi1, &mut st, &task, &mut bus));

        for j in 0..8 {
            let y = bus.read_i16(0x3000 + j * 2);
            assert!((y - 1000).abs() <= 2, "DC steady-state sample {j} drifted to {y}");
        }
        assert_eq!(bus.read_i16(0x2208), 0x1234, "A_POLEF must only write 8 bytes of state");
    }

    #[test]
    fn abi1_linear_envmixer_ramps_negative_rate_smoothly() {
        let mut bus = MockAudioBus::new();
        for i in 0..8 {
            bus.write_i16(0x2000 + i * 2, 16000);
        }
        // Seed 80-byte ENVMIX_STATE at 0x3000 with cur=10640, tgt=0, signed rate=-22.0 (-0x0016_0000).
        for lane in 0..8 {
            bus.write_i16(0x3000 + lane * 2, 10640);
            bus.write_i16(0x3020 + lane * 2, 10640);
        }
        let neg_rate = (-22i32 << 16) as u32;
        bus.write_i16(0x3040, 0);
        bus.ram[0x3042..0x3046].copy_from_slice(&neg_rate.to_be_bytes());
        bus.write_i16(0x3046, 0);
        bus.ram[0x3048..0x304C].copy_from_slice(&neg_rate.to_be_bytes());
        bus.write_i16(0x304C, 0x7FFF);
        bus.write_i16(0x304E, 0);

        bus.write_u64(0x1000, 0x0800_0100_0200_0010);
        bus.write_u64(0x1008, 0x0400_0000_0000_2000);
        bus.write_u64(0x1010, 0x0808_0300_0400_0500);
        bus.write_u64(0x1018, 0x0300_0000_0000_3000);

        let task = task(4);
        let mut st = AudioState::default();
        assert!(run(UcodeKind::AudioAbi1Linear, &mut st, &task, &mut bus));

        // At least 16 samples are done: twice 22 less, and not down to 0
        assert_eq!(bus.read_i16(0x300E), 10596);
    }

    #[test]
    fn ead_envmixer_scales_q16_dry_q8_wet_and_steps_per_8_samples() {
        let mut bus = MockAudioBus::new();
        // 16 constant input samples = 16000 at RDRAM 0x2000.
        for i in 0..16 {
            bus.write_i16(0x2000 + i * 2, 16000);
        }
        // Later EAD command list at 0x1000:
        //   0: A_CLEARBUFF(0x0940, 0x0340)
        //   1: A_LOADBUFF(0x20 bytes -> 0x03c0 from 0x2000)
        //   2: A_ENVSETUP1(reverb=0x80 (0.5x wet), ramp_l=+0x4000, ramp_r=0)
        //   3: A_ENVSETUP2(vol_l=0x4000 (0.25x), vol_r=0x8000 (0.5x))
        //   4: A_ENVMIXER(in=0x03c0, samples=16, dl=0x0940, dr=0x0ae0, wl=0x0c80, wr=0x0e20)
        //   5: A_INTERLEAVE(count=0x20, out=0x03c0, left=0x0940, right=0x0ae0)
        //   6: A_SAVEBUFF(0x40 bytes from 0x03c0 -> 0x3000)
        //   7: A_SAVEBUFF(0x20 bytes from 0x0c80 -> 0x3100)
        bus.write_u64(0x1000, 0x0200_0940_0000_0700);
        bus.write_u64(0x1008, 0x1402_03c0_0000_2000);
        bus.write_u64(0x1010, 0x1280_0000_4000_0000);
        bus.write_u64(0x1018, 0x1600_0000_4000_8000);
        bus.write_u64(0x1020, 0x133c_1000_94ae_c8e2);
        bus.write_u64(0x1028, 0x0d02_03c0_0940_0ae0);
        bus.write_u64(0x1030, 0x1504_03c0_0000_3000);
        bus.write_u64(0x1038, 0x1502_0c80_0000_3100);

        let task = task(8);
        let mut st = AudioState::default();
        assert!(run(UcodeKind::AudioEad, &mut st, &task, &mut bus));

        // Block 0 (samples 0..8): left = 16000 * 0x4000 >> 16 = 4000, right = 8000.
        assert_eq!(bus.read_i16(0x3000), 4000);
        assert_eq!(bus.read_i16(0x3002), 8000);
        assert_eq!(bus.read_i16(0x301C), 4000);
        // Block 1 (samples 8..16): left steps by +0x4000 to 0x8000 -> 8000.
        assert_eq!(bus.read_i16(0x3020), 8000);
        assert_eq!(bus.read_i16(0x3022), 8000);
        // Wet left (reverb=0x80 -> 0.5x of dry left): block 0 = 2000, block 1 = 4000.
        assert_eq!(bus.read_i16(0x3100), 2000);
        assert_eq!(bus.read_i16(0x3110), 4000);
    }

    #[test]
    fn ead_adpcm2_decodes_2bit_residuals_with_shift() {
        let mut bus = MockAudioBus::new();
        // Zero predictor codebook at 0x2000 (32 bytes) -> pure residual output: out[j] = s2 << shift.
        // 5-byte 2-bit ADPCM frame at 0x2100: header=0x80 (shift=8, pred=0),
        // data bytes = 0x5B = 0b01_01_10_11 (+1, +1, -2, -1) repeated 4 times.
        bus.ram[0x2100] = 0x80;
        bus.ram[0x2101..0x2105].fill(0x5B);

        bus.write_u64(0x1000, 0x0b00_0020_0000_2000); // A_LOADADPCM
        bus.write_u64(0x1008, 0x1401_0400_0000_2100); // A_LOADBUFF 16 bytes -> 0x0400
        bus.write_u64(0x1010, 0x0800_0400_0100_0020); // A_SETBUFF in=0x400, out=0x100, count=32
        bus.write_u64(0x1018, 0x0105_0000_0000_2200); // A_ADPCM flags=A_INIT|2BIT, state=0x2200
        bus.write_u64(0x1020, 0x1502_0120_0000_3000); // A_SAVEBUFF 32 decoded bytes -> 0x3000

        let task = task(5);
        let mut st = AudioState::default();
        assert!(run(UcodeKind::AudioEad, &mut st, &task, &mut bus));

        assert_eq!(bus.read_i16(0x3000), 256);
        assert_eq!(bus.read_i16(0x3002), 256);
        assert_eq!(bus.read_i16(0x3004), -512);
        assert_eq!(bus.read_i16(0x3006), -256);
    }

    #[test]
    fn ead_filter_convolves_8_tap_fir_and_persists_state() {
        let mut bus = MockAudioBus::new();
        // 2-tap moving average in Q15: [0x4000, 0x4000, 0, 0, 0, 0, 0, 0] at 0x2000.
        bus.write_i16(0x2000, 0x4000);
        bus.write_i16(0x2002, 0x4000);
        // 8 samples at 0x2100: [1000, 1000, ..., 1000].
        for i in 0..8 {
            bus.write_i16(0x2100 + i * 2, 1000);
        }
        // The taps go halfway to the new ones each time: 0x2000, then 0x3000. The first pass has nothing before its first sample.
        bus.write_u64(0x1000, 0x1401_0500_0000_2100); // A_LOADBUFF 16 bytes -> 0x0500
        bus.write_u64(0x1008, 0x0702_0010_0000_2000); // A_FILTER load taps, count=16
        bus.write_u64(0x1010, 0x0701_0500_0000_2200); // A_FILTER init on 0x0500, state=0x2200
        bus.write_u64(0x1018, 0x1501_0500_0000_3000); // A_SAVEBUFF -> 0x3000
        bus.write_u64(0x1020, 0x1401_0500_0000_2100); // reload 1000s
        bus.write_u64(0x1028, 0x0700_0500_0000_2200); // A_FILTER continuation
        bus.write_u64(0x1030, 0x1501_0500_0000_3100); // A_SAVEBUFF -> 0x3100

        let task = task(7);
        let mut st = AudioState::default();
        assert!(run(UcodeKind::AudioEad, &mut st, &task, &mut bus));

        assert_eq!(bus.read_i16(0x3000), 250);
        assert_eq!(bus.read_i16(0x3002), 500);
        assert_eq!(bus.read_i16(0x3100), 750);
        assert_eq!(bus.read_i16(0x220E), 1000);
    }

    #[test]
    fn the_filter_of_1080_takes_its_taps_as_they_are() {
        let mut bus = MockAudioBus::new();
        bus.put(0x2000, &[0x4000, 0x4000]);
        bus.put(0x2100, &[1000; 8]);
        bus.put(0x2210, &[0x1234; 8]);
        bus.run(
            UcodeKind::AudioEad1080,
            &[
                0x1401_0500_0000_2100,
                0x0702_0010_0000_2000,
                0x0701_0500_0000_2200,
                0x1501_0500_0000_3000,
            ],
        );
        assert_eq!(bus.get(0x3000), [500, 1000, 1000, 1000]);
        assert_eq!(bus.get(0x2200), [1000; 8]);
        assert_eq!(bus.get(0x2210), [0x1234; 8]);
    }

    #[test]
    fn ead_interl_decimates_every_second_sample_in_place() {
        let mut bus = MockAudioBus::new();
        for i in 0..8i16 {
            bus.write_i16(0x2000 + (i as usize) * 2, (i + 1) * 100);
        }
        // Load 16 bytes into 0x0400, run A_INTERL in-place (count=4 samples), save 16 bytes -> 0x3000.
        bus.write_u64(0x1000, 0x1401_0400_0000_2000);
        bus.write_u64(0x1008, 0x1100_0004_0400_0400);
        bus.write_u64(0x1010, 0x1501_0400_0000_3000);

        let task = task(3);
        let mut st = AudioState::default();
        assert!(run(UcodeKind::AudioEadEarly, &mut st, &task, &mut bus));

        assert_eq!(bus.read_i16(0x3000), 100);
        assert_eq!(bus.read_i16(0x3002), 300);
        assert_eq!(bus.read_i16(0x3004), 500);
        assert_eq!(bus.read_i16(0x3006), 700);
    }

    #[test]
    fn a_microcode_without_a_filter_is_left_to_the_rsp() {
        let mut bus = MockAudioBus::new();
        bus.ram[0x8000] = 1;
        assert!(!run(UcodeKind::AudioAbi1, &mut AudioState::default(), &task(1), &mut bus));
    }

    #[test]
    fn the_filter_is_found_past_other_data_when_the_size_is_a_byte_short() {
        let mut data = vec![0u8; 0xE0];
        data.extend(straight_filter());
        assert_eq!(find_filter(&data), Some(0xE0));
        let mut bus = MockAudioBus::new();
        bus.ram[0x8000..0x82E0].copy_from_slice(&data);
        let task = OsTask { ucode_data_size: 0x2DF, ..task(1) };
        assert!(run(UcodeKind::AudioEad, &mut AudioState::default(), &task, &mut bus));
    }

    #[test]
    fn resample_rounds_each_product() {
        let mut bus = MockAudioBus::new();
        // Four of history come first, so the first two samples are between these
        bus.put(0x3000, &[0, 1, 2, 0, 0x8000u16 as i16]);
        bus.run(
            UcodeKind::AudioAbi1,
            &[0x0800_0100_0200_0010, 0x0500_0000_0000_3000, 0x0600_0000_0000_4000],
        );
        // Row 32: 1 * 16120 rounds to 0 and 2 * 16640 to 1, where their sum would to 2
        assert_eq!(bus.get(0x4000), [1i16; 8]);
    }

    #[test]
    fn resample_goes_on_with_the_input_that_was_left() {
        let mut bus = MockAudioBus::new();
        let input: [i16; 56] = std::array::from_fn(|i| (i * 7919 % 5000) as i16);
        bus.put(0x2000, &input);
        // At 1.25, 16 samples end 8 bytes before the end of the 16 bytes of input that they are in, which is at 0x30
        let list = |flags: u64, count: u64, dram: u64, to: u64| {
            [
                0x0800_0100_0200_0070,
                0x0400_0000_0000_0000 | dram,
                0x0800_0100_0200_0000 | count,
                0x0500_A000_0000_3000 | flags << 48,
                0x0600_0000_0000_0000 | to,
            ]
        };
        bus.run(UcodeKind::AudioAbi1, &list(1, 0x40, 0x2000, 0x4100));
        bus.run(UcodeKind::AudioAbi1, &list(1, 0x20, 0x2000, 0x4000));
        assert_eq!(bus.read_i16(0x300A), 8);
        assert_eq!(bus.get::<8>(0x3010), input[16..24]);
        bus.run(UcodeKind::AudioAbi1, &list(2, 0x20, 0x2030, 0x4020));
        assert_eq!(bus.get::<32>(0x4000), bus.get::<32>(0x4100));
    }

    #[test]
    fn later_resamplers_keep_16_bytes_of_state() {
        for (kind, words) in [
            (UcodeKind::AudioEadEarly, 0),
            (UcodeKind::AudioEadMiddle, 8),
            (UcodeKind::AudioEad, 8),
        ] {
            let mut bus = MockAudioBus::new();
            bus.put(0x3010, &[0x1234; 8]);
            bus.run(kind, &[0x0800_0500_0600_0020, 0x0501_4000_0000_3000]);
            let kept = bus.get::<8>(0x3010).iter().filter(|v| **v == 0x1234).count();
            assert_eq!(kept, words, "{kind:?}");
        }
    }

    #[test]
    fn mixer_scales_what_was_there_too() {
        let mut bus = MockAudioBus::new();
        bus.put(0x2000, &[32767, -32768, 1000, 3, 0, 0, 0, 0]);
        // Into 0x100, with a gain of nothing
        bus.run(
            UcodeKind::AudioAbi1,
            &[
                0x0800_0100_0100_0020,
                0x0400_0000_0000_2000,
                0x0C00_0000_0200_0100,
                0x0600_0000_0000_3000,
            ],
        );
        assert_eq!(bus.get(0x3000), [32766, -32767, 1000, 3]);
    }

    #[test]
    fn envelopes_start_in_eighths_of_a_step() {
        let start = |rate: u32, envelope| {
            Ramp::start(0x1000, 0x4000, rate, envelope).lanes.map(|lane| lane >> 16)
        };
        // Twice the volume each eight samples, and 0x100 more each
        assert_eq!(
            start(0x2_0000, Envelope::Factor),
            [0x1200, 0x1400, 0x1600, 0x1800, 0x1A00, 0x1C00, 0x1E00, 0x1FFF]
        );
        assert_eq!(
            start(0x100_0000, Envelope::Step),
            [0x1020, 0x1040, 0x1060, 0x1080, 0x10A0, 0x10C0, 0x10E0, 0x10FF]
        );
    }

    #[test]
    fn the_lowest_bits_of_the_gains_turn_a_side_over_in_later_n_audio() {
        let sides = |kind, dry: u64, wet: u64| {
            let mut bus = MockAudioBus::new();
            bus.put(0x2000, &[0x4000; 184]);
            bus.run(
                kind,
                &[
                    0x0417_0000_0000_2000,
                    0x0200_04E0_0000_05C0,
                    0x0906_4000_0000_0000 | dry << 16 | wet,
                    0x0904_4000_0000_0000,
                    0x0900_4000_0000_0000,
                    0x0301_4000_0000_3000,
                    0x0601_04E0_0000_4000,
                    0x0601_0650_0000_4100,
                ],
            );
            (bus.read_i16(0x4000).signum(), bus.read_i16(0x4100).signum())
        };
        assert_eq!(sides(UcodeKind::AudioAbi2, 0x4001, 0x4001), (1, 1));
        assert_eq!(sides(UcodeKind::AudioAbi2Surround, 0x4000, 0x4000), (1, 1));
        assert_eq!(sides(UcodeKind::AudioAbi2Surround, 0x4001, 0x4000), (-1, 1));
        assert_eq!(sides(UcodeKind::AudioAbi2Surround, 0x4000, 0x4001), (1, -1));
    }

    #[test]
    fn envelopes_stop_at_their_target() {
        let stop = |volume: i32, target, rate: u32, envelope| {
            let mut ramp = Ramp { lanes: [volume << 16; 8], target, rate, envelope };
            ramp.next();
            ramp.lanes[0] >> 16
        };
        assert_eq!(stop(0x3000, 0x4000, 0x2_0000, Envelope::Factor), 0x4000);
        assert_eq!(stop(0x3000, 0x2000, 0x8000, Envelope::Factor), 0x2000);
        assert_eq!(stop(0x3F80, 0x4000, 0x100_0000, Envelope::Step), 0x4000);
        // Below nothing, only N-Audio compares with signs on the way up
        assert_eq!(stop(0x1000, -0x7000, 0x100_0000, Envelope::Step), 0x1100);
        assert_eq!(stop(0x1000, -0x7000, 0x100_0000, Envelope::StepNAudio), -0x7000);
    }

    #[test]
    fn ead_reverb_gain_has_a_ramp_but_not_in_the_first() {
        for (kind, second) in [(UcodeKind::AudioEad, 6000), (UcodeKind::AudioEadEarly, 4000)] {
            let mut bus = MockAudioBus::new();
            bus.put(0x2000, &[16000; 16]);
            bus.run(
                kind,
                &[
                    0x0200_0500_0000_0400,
                    0x1402_0480_0000_2000,
                    0x1280_4000_0000_0000,
                    0x1600_0000_8000_8000,
                    0x1348_1000_5060_7080,
                    0x1502_0700_0000_3000,
                ],
            );
            assert_eq!((bus.read_i16(0x3000), bus.read_i16(0x3010)), (4000, second), "{kind:?}");
        }
    }

    #[test]
    fn ead_envelopes_do_8_samples_at_once_in_the_first_and_16_later() {
        for (kind, ninth) in [(UcodeKind::AudioEadEarly, 0), (UcodeKind::AudioEad, 8000)] {
            let mut bus = MockAudioBus::new();
            bus.put(0x2000, &[16000; 16]);
            bus.run(
                kind,
                &[
                    0x0200_0500_0000_0400,
                    0x1402_0480_0000_2000,
                    0x1600_0000_8000_8000,
                    0x1348_0800_5060_7080,
                    0x1502_0500_0000_3000,
                ],
            );
            assert_eq!((bus.read_i16(0x3000), bus.read_i16(0x3010)), (8000, ninth), "{kind:?}");
        }
    }

    #[test]
    fn adpcm_shifts_by_12_at_most() {
        let mut bus = MockAudioBus::new();
        // A header with a shift of 15, and residuals of 1
        bus.ram[0x2100] = 0xF0;
        bus.ram[0x2101..0x2109].fill(0x11);
        bus.run(
            UcodeKind::AudioAbi1,
            &[
                0x0800_0400_0100_0020,
                0x0400_0000_0000_2100,
                0x0101_0000_0000_2200,
                0x0800_0000_0120_0020,
                0x0600_0000_0000_3000,
            ],
        );
        assert_eq!(bus.get(0x3000), [4096; 16]);
    }

    #[test]
    fn dma_ignores_the_low_three_bits() {
        let mut bus = MockAudioBus::new();
        bus.put(0x2000, &[1, 2, 3, 4, 5, 6, 7, 8]);
        bus.run(
            UcodeKind::AudioAbi1,
            &[0x0800_0102_0104_000A, 0x0400_0000_0000_2006, 0x0600_0000_0000_3002],
        );
        assert_eq!(bus.get(0x3000), [1, 2, 3, 4, 5, 6, 7, 8]);
    }
}
