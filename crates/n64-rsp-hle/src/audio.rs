//! **Clean-room N64 Audio ABI HLE (`aspMain` ABI 1 & ABI 2).**
//!
//! Executes standard libultra audio command lists natively in Rust directly against RDRAM,
//! matching the public N64 Audio ABI specification (ADPCM decode, pitch resample, envelope
//! mixer, wet/dry mixer, stereo interleave, and 1-pole filter).

use crate::{HleBus, OsTask};

// Standard N64 Audio ABI flags (public `libultra` `abi.h` constants).
const A_INIT: u8 = 0x01;
const A_LOOP: u8 = 0x02;
const A_LEFT: u8 = 0x02;
const A_VOL: u8 = 0x04;
const A_AUX: u8 = 0x08;

/// Persistent audio HLE scratchpad and register state across audio tasks.
#[derive(Debug)]
pub struct AudioState {
    /// Virtual DMEM audio scratchpad (64 KiB to avoid wrap/clip issues across ABI variants).
    buf: Box<[u8; 0x10000]>,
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
    ead_env_reverb: u8,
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
    resample_scratch: Vec<i32>,
    /// Reusable scratch buffer for `A_INTERLEAVE` (avoids per-task heap allocations).
    interleave_scratch: Vec<i16>,
}

impl Default for AudioState {
    fn default() -> Self {
        Self {
            buf: vec![0u8; 0x10000].into_boxed_slice().try_into().unwrap(),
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
            ead_env_ramp_l: 0,
            ead_env_ramp_r: 0,
            ead_env_vol_l: 0,
            ead_env_vol_r: 0,
            ead_filter_count: 0,
            ead_filter_taps: [0; 8],
            cmd_scratch: Vec::with_capacity(2048),
            resample_scratch: Vec::with_capacity(512),
            interleave_scratch: Vec::with_capacity(512),
        }
    }
}

#[inline(always)]
fn clamp_i16(v: i32) -> i16 {
    v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

/// 64-phase 4-tap Kaiser-windowed sinc (`cutoff = 0.85`, `beta = 4.0`) Q15 polyphase resampler table.
/// Suppresses ultrasonic spectral imaging when upsampling low-rate N64 voices (8-16 kHz -> 32 kHz).
fn resample_lut() -> &'static [[i32; 4]; 64] {
    use std::sync::OnceLock;
    static LUT: OnceLock<[[i32; 4]; 64]> = OnceLock::new();
    LUT.get_or_init(|| {
        fn bessel_i0(x: f64) -> f64 {
            let mut sum = 1.0;
            let mut term = 1.0;
            let mut k = 1.0;
            while k <= 24.0 {
                term *= (x * x) / (4.0 * k * k);
                sum += term;
                k += 1.0;
            }
            sum
        }
        fn sinc(x: f64) -> f64 {
            if x.abs() < 1e-12 {
                1.0
            } else {
                (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x)
            }
        }
        let beta = 4.0;
        let cutoff = 0.85;
        let inv_i0 = 1.0 / bessel_i0(beta);
        let mut table = [[0i32; 4]; 64];
        for (p, row) in table.iter_mut().enumerate() {
            let frac = (p as f64) / 64.0;
            let mut taps = [0.0f64; 4];
            let mut sum = 0.0;
            for (k, slot) in taps.iter_mut().enumerate() {
                let t = (k as f64 - 1.0) - frac;
                let u = t * 0.5;
                let w = bessel_i0(beta * (1.0 - u * u).max(0.0).sqrt()) * inv_i0;
                let v = sinc(t * cutoff) * w;
                *slot = v;
                sum += v;
            }
            let mut qsum = 0i32;
            for k in 0..4 {
                row[k] = ((taps[k] / sum) * 32768.0).round() as i32;
                qsum += row[k];
            }
            row[1] += 32768 - qsum;
        }
        table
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

    fn cmd_clearbuff(&mut self, w0: u32, w1: u32) {
        let addr = (w0 & 0xFFFF) as usize;
        let count = (w1 & 0xFFFF) as usize;
        let end = addr.saturating_add(count).min(self.buf.len());
        self.buf[addr..end].fill(0);
    }

    fn cmd_dmemmove(&mut self, w0: u32, w1: u32) {
        let src = (w0 & 0xFFFF) as usize;
        let dst = ((w1 >> 16) & 0xFFFF) as usize;
        let count = (w1 & 0xFFFF) as usize;
        if count == 0 || src + count > self.buf.len() || dst + count > self.buf.len() {
            return;
        }
        self.buf.copy_within(src..src + count, dst);
    }

    fn cmd_loadbuff<B: HleBus>(&mut self, w1: u32, bus: &mut B) {
        let count = usize::from(self.count);
        let dst = usize::from(self.in_buf);
        if count == 0 || dst + count > self.buf.len() {
            return;
        }
        let dram = self.seg_addr(w1);
        bus.rdram_read(dram, &mut self.buf[dst..dst + count]);
    }

    fn cmd_savebuff<B: HleBus>(&mut self, w1: u32, bus: &mut B) {
        let count = usize::from(self.count);
        let src = usize::from(self.out_buf);
        if count == 0 || src + count > self.buf.len() {
            return;
        }
        let dram = self.seg_addr(w1);
        bus.rdram_write(dram, &self.buf[src..src + count]);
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

    fn cmd_adpcm<B: HleBus>(&mut self, w0: u32, w1: u32, bus: &mut B) {
        let flags = ((w0 >> 16) & 0xFF) as u8;
        let state_addr = self.seg_addr(w1);
        let mut out = [0i16; 16];

        if (flags & A_INIT) == 0 {
            let load_addr = if (flags & A_LOOP) != 0 { self.loop_addr } else { state_addr };
            let mut raw = [0u8; 32];
            bus.rdram_read(load_addr, &mut raw);
            for i in 0..16 {
                out[i] = i16::from_be_bytes([raw[i * 2], raw[i * 2 + 1]]);
            }
        }

        let mut in_pos = usize::from(self.in_buf);
        let mut out_pos = usize::from(self.out_buf);
        let mut rem = usize::from(self.count);

        // Standard N64 `aspMain` ABI 1 writes the 16-sample (32-byte) history at `out_buf..out_buf+32`
        // BEFORE the newly decoded frames (`out_buf+32..out_buf+32+count`), so `A_RESAMPLE` can index
        // back into the previous frame's tail cleanly.
        for &s in &out {
            self.write_i16(out_pos, s);
            out_pos += 2;
        }

        while rem > 0 {
            let header = self.buf[in_pos & 0xFFFF];
            in_pos += 1;
            let shift = (header >> 4) & 0x0F;
            let pred = usize::from(header & 0x0F);
            let table_base = (pred * 16).min(self.adpcm_table.len().saturating_sub(16));
            let mut p0 = [0i32; 8];
            let mut p1 = [0i32; 8];
            for j in 0..8 {
                p0[j] = i32::from(self.adpcm_table[table_base + j]);
                p1[j] = i32::from(self.adpcm_table[table_base + 8 + j]);
            }

            // Unpack 8 bytes into 16 signed 4-bit residuals scaled by `1 << shift` (shift > 12 -> 0).
            let mut x = [0i32; 16];
            if shift <= 12 {
                let sh = u32::from(shift);
                let in_off = in_pos & 0xFFFF;
                if in_off + 8 <= self.buf.len() {
                    let bytes = &self.buf[in_off..in_off + 8];
                    for i in 0..8 {
                        let b = bytes[i];
                        let hi = (i32::from(b >> 4) << 28) >> 28;
                        let lo = (i32::from(b & 0x0F) << 28) >> 28;
                        x[i * 2] = hi << sh;
                        x[i * 2 + 1] = lo << sh;
                    }
                } else {
                    for i in 0..8 {
                        let b = self.buf[(in_pos + i) & 0xFFFF];
                        let hi = (i32::from(b >> 4) << 28) >> 28;
                        let lo = (i32::from(b & 0x0F) << 28) >> 28;
                        x[i * 2] = hi << sh;
                        x[i * 2 + 1] = lo << sh;
                    }
                }
            }
            in_pos += 8;

            // Decode two 8-sample sub-frames using N64 order-2 VADPCM matrix.
            let mut l1 = i32::from(out[14]);
            let mut l2 = i32::from(out[15]);
            for j in 0..8 {
                let mut acc = p0[j] * l1 + p1[j] * l2 + (x[j] << 11);
                for k in 0..j {
                    acc += p1[j - 1 - k] * x[k];
                }
                out[j] = clamp_i16(acc >> 11);
            }
            l1 = i32::from(out[6]);
            l2 = i32::from(out[7]);
            for j in 0..8 {
                let mut acc = p0[j] * l1 + p1[j] * l2 + (x[8 + j] << 11);
                for k in 0..j {
                    acc += p1[j - 1 - k] * x[8 + k];
                }
                out[8 + j] = clamp_i16(acc >> 11);
            }

            let out_off = out_pos & 0xFFFE;
            if out_off + 32 <= self.buf.len() {
                let dst = &mut self.buf[out_off..out_off + 32];
                for (i, &s) in out.iter().enumerate() {
                    let b = s.to_be_bytes();
                    dst[i * 2] = b[0];
                    dst[i * 2 + 1] = b[1];
                }
                out_pos += 32;
            } else {
                for &s in &out {
                    self.write_i16(out_pos, s);
                    out_pos += 2;
                }
            }
            rem = rem.saturating_sub(32);
        }

        let mut save = [0u8; 32];
        for i in 0..16 {
            let b = out[i].to_be_bytes();
            save[i * 2] = b[0];
            save[i * 2 + 1] = b[1];
        }
        bus.rdram_write(state_addr, &save);
    }

    fn cmd_resample<B: HleBus>(&mut self, w0: u32, w1: u32, bus: &mut B) {
        let flags = ((w0 >> 16) & 0xFF) as u8;
        let pitch = (w0 & 0xFFFF) << 1; // 16.16 step (0x8000 in w0 -> 0x10000 = 1.0x)
        let state_addr = self.seg_addr(w1);

        let mut hist = [0i16; 4];
        let mut accum: u32 = 0;
        if (flags & A_INIT) == 0 {
            let mut raw = [0u8; 16];
            bus.rdram_read(state_addr, &mut raw);
            for i in 0..4 {
                hist[i] = i16::from_be_bytes([raw[i * 2], raw[i * 2 + 1]]);
            }
            accum = u32::from(u16::from_be_bytes([raw[8], raw[9]]));
        }

        let samples = usize::from(self.count) / 2;
        let in_base = usize::from(self.in_buf);
        let out_base = usize::from(self.out_buf);

        // Pre-copy needed input samples into reusable scratch in case in_buf == out_buf.
        let max_src = (((samples as u64 * u64::from(pitch) + u64::from(accum)) >> 16) as usize) + 6;
        self.resample_scratch.clear();
        self.resample_scratch.reserve(max_src);
        for &h in &hist {
            self.resample_scratch.push(i32::from(h));
        }
        let body_n = max_src.saturating_sub(4);
        if (in_base & 1) == 0 && in_base + body_n * 2 <= self.buf.len() {
            let slice = &self.buf[in_base..in_base + body_n * 2];
            for chunk in slice.as_chunks::<2>().0 {
                self.resample_scratch.push(i32::from(i16::from_be_bytes(*chunk)));
            }
        } else {
            for idx in 0..body_n {
                let o = (in_base + idx * 2) & 0xFFFE;
                self.resample_scratch
                    .push(i32::from(i16::from_be_bytes([self.buf[o], self.buf[o + 1]])));
            }
        }

        let lut = resample_lut();
        let src = &self.resample_scratch;
        let out_off = out_base & 0xFFFE;
        if out_off + samples * 2 <= self.buf.len() {
            let dst = &mut self.buf[out_off..out_off + samples * 2];
            for chunk in dst.as_chunks_mut::<2>().0 {
                let idx = (accum >> 16) as usize;
                let phase = ((accum >> 10) & 0x3F) as usize;
                let taps = &lut[phase];
                let interp = (src[idx] * taps[0]
                    + src[idx + 1] * taps[1]
                    + src[idx + 2] * taps[2]
                    + src[idx + 3] * taps[3])
                    >> 15;
                *chunk = clamp_i16(interp).to_be_bytes();
                accum = accum.wrapping_add(pitch);
            }
        } else {
            for i in 0..samples {
                let idx = (accum >> 16) as usize;
                let phase = ((accum >> 10) & 0x3F) as usize;
                let taps = &lut[phase];
                let interp = (src[idx] * taps[0]
                    + src[idx + 1] * taps[1]
                    + src[idx + 2] * taps[2]
                    + src[idx + 3] * taps[3])
                    >> 15;
                let o = (out_base + i * 2) & 0xFFFE;
                let b = clamp_i16(interp).to_be_bytes();
                self.buf[o] = b[0];
                self.buf[o + 1] = b[1];
                accum = accum.wrapping_add(pitch);
            }
        }

        let end_idx = (accum >> 16) as usize;
        let mut save = [0u8; 16];
        for i in 0..4 {
            let s = self.resample_scratch.get(end_idx + i).copied().unwrap_or(0) as i16;
            let b = s.to_be_bytes();
            save[i * 2] = b[0];
            save[i * 2 + 1] = b[1];
        }
        let frac_bytes = ((accum & 0xFFFF) as u16).to_be_bytes();
        save[8] = frac_bytes[0];
        save[9] = frac_bytes[1];
        bus.rdram_write(state_addr, &save);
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

    fn cmd_envmixer<B: HleBus>(&mut self, w0: u32, w1: u32, bus: &mut B, linear_env: bool) {
        let flags = ((w0 >> 16) & 0xFF) as u8;
        let state_addr = self.seg_addr(w1);
        let aux = (flags & A_AUX) != 0;

        // Standard N64 `aspMain` ABI 1 `ENVMIX_STATE` (80 bytes):
        //   [ 0..16] : 8-lane current left volume integer (`i16[8]`)
        //   [16..32] : 8-lane current left volume fraction (`u16[8]`)
        //   [32..48] : 8-lane current right volume integer (`i16[8]`)
        //   [48..64] : 8-lane current right volume fraction (`u16[8]`)
        //   [64..66] : `vol_tgt_left` (`i16`)
        //   [66..70] : `vol_rate_left` (`u32` exponential multiplier or `i32` linear step per 8 samples)
        //   [70..72] : `vol_tgt_right` (`i16`)
        //   [72..76] : `vol_rate_right` (`u32` exponential multiplier or `i32` linear step per 8 samples)
        //   [76..78] : `vol_dry` (`i16`)
        //   [78..80] : `vol_wet` (`i16`)
        let (mut cur_l, mut cur_r, tgt_l, tgt_r, rate_l, rate_r, dry, wet) = if (flags & A_INIT)
            != 0
        {
            (
                f64::from(self.vol_left),
                f64::from(self.vol_right),
                f64::from(self.vol_tgt_left),
                f64::from(self.vol_tgt_right),
                self.vol_rate_left,
                self.vol_rate_right,
                i32::from(self.vol_dry),
                i32::from(self.vol_wet),
            )
        } else {
            let mut raw = [0u8; 80];
            bus.rdram_read(state_addr, &mut raw);
            let r_i16 = |o: usize| i16::from_be_bytes([raw[o], raw[o + 1]]);
            let r_u16 = |o: usize| u16::from_be_bytes([raw[o], raw[o + 1]]);
            let r_u32 = |o: usize| u32::from_be_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
            let cl = f64::from(r_i16(14)) + f64::from(r_u16(30)) * (1.0 / 65536.0);
            let cr = f64::from(r_i16(46)) + f64::from(r_u16(62)) * (1.0 / 65536.0);
            (
                cl,
                cr,
                f64::from(r_i16(64)),
                f64::from(r_i16(70)),
                r_u32(66),
                r_u32(72),
                i32::from(r_i16(76)),
                i32::from(r_i16(78)),
            )
        };

        let samples = usize::from(self.count) / 2;
        let in_b = usize::from(self.in_buf);
        let dl_b = usize::from(self.out_buf);
        let dr_b = usize::from(self.dry_right);
        let wl_b = usize::from(self.wet_left);
        let wr_b = usize::from(self.wet_right);

        // Standard ABI 1 (`aspMain`) uses unsigned 16.16 exponential multipliers per 8-sample block,
        // while early/Rare ABI 1 (`f445f9aa`, Blast Corps & Diddy Kong Racing) uses signed 16.16
        // linear deltas per 8-sample block.
        let step_l = if linear_env {
            f64::from(rate_l as i32) * (1.0 / 65536.0)
        } else if rate_l == 0 {
            1.0
        } else {
            f64::from(rate_l) * (1.0 / 65536.0)
        };
        let step_r = if linear_env {
            f64::from(rate_r as i32) * (1.0 / 65536.0)
        } else if rate_r == 0 {
            1.0
        } else {
            f64::from(rate_r) * (1.0 / 65536.0)
        };

        let advance = |cur: f64, tgt: f64, param: f64| -> f64 {
            if linear_env {
                let next = cur + param;
                if param >= 0.0 { next.min(tgt) } else { next.max(tgt) }
            } else {
                let base = if cur == 0.0 && param > 1.0 && tgt > 0.0 { 1.0 } else { cur };
                let next = base * param;
                if param >= 1.0 { next.min(tgt) } else { next.max(tgt) }
            }
        };

        let mut last_l = [cur_l; 8];
        let mut last_r = [cur_r; 8];
        let mut i = 0usize;
        while i < samples {
            let next_l = advance(cur_l, tgt_l, step_l);
            let next_r = advance(cur_r, tgt_r, step_r);
            let chunk = (samples - i).min(8);
            if next_l == cur_l && next_r == cur_r {
                let gl = (cur_l.floor() as i32).clamp(-32768, 32767);
                let gr = (cur_r.floor() as i32).clamp(-32768, 32767);
                for k in 0..chunk {
                    last_l[k] = cur_l;
                    last_r[k] = cur_r;
                    let off = (i + k) * 2;
                    let s = i32::from(self.read_i16(in_b + off));
                    let l = (s * gl) >> 15;
                    let r = (s * gr) >> 15;

                    let dl = i32::from(self.read_i16(dl_b + off)) + ((l * dry) >> 15);
                    let dr = i32::from(self.read_i16(dr_b + off)) + ((r * dry) >> 15);
                    self.write_i16(dl_b + off, clamp_i16(dl));
                    self.write_i16(dr_b + off, clamp_i16(dr));

                    if aux {
                        let wl = i32::from(self.read_i16(wl_b + off)) + ((l * wet) >> 15);
                        let wr = i32::from(self.read_i16(wr_b + off)) + ((r * wet) >> 15);
                        self.write_i16(wl_b + off, clamp_i16(wl));
                        self.write_i16(wr_b + off, clamp_i16(wr));
                    }
                }
            } else {
                let dl_step = (next_l - cur_l) * 0.125;
                let dr_step = (next_r - cur_r) * 0.125;
                for k in 0..chunk {
                    let vl = cur_l + dl_step * ((k + 1) as f64);
                    let vr = cur_r + dr_step * ((k + 1) as f64);
                    last_l[k] = vl;
                    last_r[k] = vr;
                    let gl = (vl.floor() as i32).clamp(-32768, 32767);
                    let gr = (vr.floor() as i32).clamp(-32768, 32767);
                    let off = (i + k) * 2;
                    let s = i32::from(self.read_i16(in_b + off));
                    let l = (s * gl) >> 15;
                    let r = (s * gr) >> 15;

                    let dl = i32::from(self.read_i16(dl_b + off)) + ((l * dry) >> 15);
                    let dr = i32::from(self.read_i16(dr_b + off)) + ((r * dry) >> 15);
                    self.write_i16(dl_b + off, clamp_i16(dl));
                    self.write_i16(dr_b + off, clamp_i16(dr));

                    if aux {
                        let wl = i32::from(self.read_i16(wl_b + off)) + ((l * wet) >> 15);
                        let wr = i32::from(self.read_i16(wr_b + off)) + ((r * wet) >> 15);
                        self.write_i16(wl_b + off, clamp_i16(wl));
                        self.write_i16(wr_b + off, clamp_i16(wr));
                    }
                }
            }
            cur_l = next_l;
            cur_r = next_r;
            i += 8;
        }

        let mut save = [0u8; 80];
        for lane in 0..8 {
            let l_fp =
                (last_l[lane] * 65536.0).clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
            let r_fp =
                (last_r[lane] * 65536.0).clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
            save[lane * 2..lane * 2 + 2].copy_from_slice(&((l_fp >> 16) as i16).to_be_bytes());
            save[16 + lane * 2..16 + lane * 2 + 2].copy_from_slice(&(l_fp as u16).to_be_bytes());
            save[32 + lane * 2..32 + lane * 2 + 2]
                .copy_from_slice(&((r_fp >> 16) as i16).to_be_bytes());
            save[48 + lane * 2..48 + lane * 2 + 2].copy_from_slice(&(r_fp as u16).to_be_bytes());
        }
        save[64..66].copy_from_slice(&(tgt_l as i16).to_be_bytes());
        save[66..70].copy_from_slice(&rate_l.to_be_bytes());
        save[70..72].copy_from_slice(&(tgt_r as i16).to_be_bytes());
        save[72..76].copy_from_slice(&rate_r.to_be_bytes());
        save[76..78].copy_from_slice(&(dry as i16).to_be_bytes());
        save[78..80].copy_from_slice(&(wet as i16).to_be_bytes());
        bus.rdram_write(state_addr, &save);
    }

    fn cmd_mixer(&mut self, w0: u32, w1: u32) {
        let gain = i32::from((w0 & 0xFFFF) as i16);
        let in_b = ((w1 >> 16) & 0xFFFF) as usize;
        let out_b = (w1 & 0xFFFF) as usize;
        let samples = usize::from(self.count) / 2;
        for i in 0..samples {
            let s_in = i32::from(self.read_i16(in_b + i * 2));
            let s_out = i32::from(self.read_i16(out_b + i * 2));
            self.write_i16(out_b + i * 2, clamp_i16(s_out + ((s_in * gain) >> 15)));
        }
    }

    fn cmd_interleave(&mut self, w1: u32) {
        let left_b = ((w1 >> 16) & 0xFFFF) as usize;
        let right_b = (w1 & 0xFFFF) as usize;
        let out_b = usize::from(self.out_buf);
        let samples = usize::from(self.count) / 2;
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

    /// Order-1/2 IIR pole filter (`A_POLEF` in ABI 1) using the 16-entry Q14 coefficient table
    /// (`p0[0..8]`, `p1[0..8]`) loaded by `A_LOADADPCM` and an 8-byte (`[i16; 4]`) `POLEF_STATE`
    /// buffer (`l1 = state[2]`, `l2 = state[3]`).
    fn cmd_polef<B: HleBus>(&mut self, w0: u32, w1: u32, bus: &mut B) {
        let flags = ((w0 >> 16) & 0xFF) as u8;
        let gain = (w0 & 0xFFFF) as u16;
        let state_addr = self.seg_addr(w1);
        let mut last = [0i16; 4];
        if (flags & A_INIT) == 0 {
            let mut raw = [0u8; 8];
            bus.rdram_read(state_addr, &mut raw);
            for (j, slot) in last.iter_mut().enumerate() {
                *slot = i16::from_be_bytes([raw[j * 2], raw[j * 2 + 1]]);
            }
        }
        let samples = usize::from(self.count) / 2;
        let in_b = usize::from(self.in_buf);
        let out_b = usize::from(self.out_buf);
        let g = i64::from(gain);
        let mut p0 = [0i64; 8];
        let mut p1 = [0i64; 8];
        for j in 0..8 {
            p0[j] = i64::from(self.adpcm_table[j]);
            p1[j] = i64::from(self.adpcm_table[8 + j]);
        }

        let mut i = 0usize;
        while i < samples {
            let chunk = (samples - i).min(8);
            let mut x = [0i64; 8];
            for (j, slot) in x.iter_mut().enumerate().take(chunk) {
                let s = i64::from(self.read_i16(in_b + (i + j) * 2));
                *slot = s * g; // Q14 scaled input sample (`s * gain`)
            }
            let l1 = i64::from(last[2]);
            let l2 = i64::from(last[3]);
            let mut y = [0i16; 8];
            for j in 0..chunk {
                let mut acc = p0[j] * l1 + p1[j] * l2 + x[j];
                for k in 0..j {
                    acc += (p1[j - 1 - k] * x[k]) >> 14;
                }
                y[j] = clamp_i16((acc >> 14) as i32);
                self.write_i16(out_b + (i + j) * 2, y[j]);
            }
            if chunk >= 4 {
                last.copy_from_slice(&y[chunk - 4..chunk]);
            } else if chunk > 0 {
                last.rotate_left(chunk);
                last[4 - chunk..].copy_from_slice(&y[..chunk]);
            }
            i += 8;
        }

        let mut save = [0u8; 8];
        for (j, &s) in last.iter().enumerate() {
            save[j * 2..j * 2 + 2].copy_from_slice(&s.to_be_bytes());
        }
        bus.rdram_write(state_addr, &save);
    }

    /// N-Audio (`n_aspMain`) envelope mixer: linear signed 16.16 ramp per 8-sample block,
    /// mixing `in_buf` into `out_buf`/`dry_right` and `wet_left`/`wet_right`.
    fn cmd_envmixer_n<B: HleBus>(&mut self, flags: u8, state_addr: u32, bus: &mut B) {
        // Standard N-Audio (`n_aspMain`) `ENVMIX_STATE` (80 bytes, identical layout to ABI 1,
        // except `vol_rate_left/right` are signed 16.16 linear steps per 8-sample block).
        let (mut cur_l, mut cur_r, tgt_l, tgt_r, rate_l, rate_r, dry, wet) = if (flags & A_INIT)
            != 0
        {
            (
                f64::from(self.vol_left),
                f64::from(self.vol_right),
                f64::from(self.vol_tgt_left),
                f64::from(self.vol_tgt_right),
                self.vol_rate_left as i32,
                self.vol_rate_right as i32,
                i32::from(self.vol_dry),
                i32::from(self.vol_wet),
            )
        } else {
            let mut raw = [0u8; 80];
            bus.rdram_read(state_addr, &mut raw);
            let r_i16 = |o: usize| i16::from_be_bytes([raw[o], raw[o + 1]]);
            let r_u16 = |o: usize| u16::from_be_bytes([raw[o], raw[o + 1]]);
            let r_i32 = |o: usize| i32::from_be_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
            let cl = f64::from(r_i16(14)) + f64::from(r_u16(30)) * (1.0 / 65536.0);
            let cr = f64::from(r_i16(46)) + f64::from(r_u16(62)) * (1.0 / 65536.0);
            (
                cl,
                cr,
                f64::from(r_i16(64)),
                f64::from(r_i16(70)),
                r_i32(66),
                r_i32(72),
                i32::from(r_i16(76)),
                i32::from(r_i16(78)),
            )
        };

        let samples = usize::from(self.count) / 2;
        let in_b = usize::from(self.in_buf);
        let dl_b = usize::from(self.out_buf);
        let dr_b = usize::from(self.dry_right);
        let wl_b = usize::from(self.wet_left);
        let wr_b = usize::from(self.wet_right);
        let step_l = f64::from(rate_l) * (1.0 / 65536.0);
        let step_r = f64::from(rate_r) * (1.0 / 65536.0);

        let step_lin = |cur: f64, tgt: f64, step: f64| -> f64 {
            let next = cur + step;
            if step >= 0.0 { next.min(tgt) } else { next.max(tgt) }
        };

        let mut last_l = [cur_l; 8];
        let mut last_r = [cur_r; 8];
        let mut i = 0usize;
        while i < samples {
            let next_l = step_lin(cur_l, tgt_l, step_l);
            let next_r = step_lin(cur_r, tgt_r, step_r);
            let chunk = (samples - i).min(8);
            if next_l == cur_l && next_r == cur_r {
                let gl = (cur_l.floor() as i32).clamp(-32768, 32767);
                let gr = (cur_r.floor() as i32).clamp(-32768, 32767);
                for k in 0..chunk {
                    last_l[k] = cur_l;
                    last_r[k] = cur_r;
                    let off = (i + k) * 2;
                    let s = i32::from(self.read_i16(in_b + off));
                    let l = (s * gl) >> 15;
                    let r = (s * gr) >> 15;

                    let dl = i32::from(self.read_i16(dl_b + off)) + ((l * dry) >> 15);
                    let dr = i32::from(self.read_i16(dr_b + off)) + ((r * dry) >> 15);
                    self.write_i16(dl_b + off, clamp_i16(dl));
                    self.write_i16(dr_b + off, clamp_i16(dr));

                    if wet != 0 {
                        let wl = i32::from(self.read_i16(wl_b + off)) + ((l * wet) >> 15);
                        let wr = i32::from(self.read_i16(wr_b + off)) + ((r * wet) >> 15);
                        self.write_i16(wl_b + off, clamp_i16(wl));
                        self.write_i16(wr_b + off, clamp_i16(wr));
                    }
                }
            } else {
                let dl_step = (next_l - cur_l) * 0.125;
                let dr_step = (next_r - cur_r) * 0.125;
                for k in 0..chunk {
                    let vl = cur_l + dl_step * ((k + 1) as f64);
                    let vr = cur_r + dr_step * ((k + 1) as f64);
                    last_l[k] = vl;
                    last_r[k] = vr;
                    let gl = (vl.floor() as i32).clamp(-32768, 32767);
                    let gr = (vr.floor() as i32).clamp(-32768, 32767);
                    let off = (i + k) * 2;
                    let s = i32::from(self.read_i16(in_b + off));
                    let l = (s * gl) >> 15;
                    let r = (s * gr) >> 15;

                    let dl = i32::from(self.read_i16(dl_b + off)) + ((l * dry) >> 15);
                    let dr = i32::from(self.read_i16(dr_b + off)) + ((r * dry) >> 15);
                    self.write_i16(dl_b + off, clamp_i16(dl));
                    self.write_i16(dr_b + off, clamp_i16(dr));

                    if wet != 0 {
                        let wl = i32::from(self.read_i16(wl_b + off)) + ((l * wet) >> 15);
                        let wr = i32::from(self.read_i16(wr_b + off)) + ((r * wet) >> 15);
                        self.write_i16(wl_b + off, clamp_i16(wl));
                        self.write_i16(wr_b + off, clamp_i16(wr));
                    }
                }
            }
            cur_l = next_l;
            cur_r = next_r;
            i += 8;
        }

        let mut save = [0u8; 80];
        for lane in 0..8 {
            let l_fp =
                (last_l[lane] * 65536.0).clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
            let r_fp =
                (last_r[lane] * 65536.0).clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32;
            save[lane * 2..lane * 2 + 2].copy_from_slice(&((l_fp >> 16) as i16).to_be_bytes());
            save[16 + lane * 2..16 + lane * 2 + 2].copy_from_slice(&(l_fp as u16).to_be_bytes());
            save[32 + lane * 2..32 + lane * 2 + 2]
                .copy_from_slice(&((r_fp >> 16) as i16).to_be_bytes());
            save[48 + lane * 2..48 + lane * 2 + 2].copy_from_slice(&(r_fp as u16).to_be_bytes());
        }
        save[64..66].copy_from_slice(&(tgt_l as i16).to_be_bytes());
        save[66..70].copy_from_slice(&rate_l.to_be_bytes());
        save[70..72].copy_from_slice(&(tgt_r as i16).to_be_bytes());
        save[72..76].copy_from_slice(&rate_r.to_be_bytes());
        save[76..78].copy_from_slice(&(dry as i16).to_be_bytes());
        save[78..80].copy_from_slice(&(wet as i16).to_be_bytes());
        bus.rdram_write(state_addr, &save);
    }

    /// 2-bit EAD VADPCM decoder (`A_ADPCM` with `flags & 0x04 != 0`, 5 bytes -> 16 samples).
    fn cmd_adpcm2<B: HleBus>(&mut self, w0: u32, w1: u32, bus: &mut B) {
        let flags = ((w0 >> 16) & 0xFF) as u8;
        let state_addr = self.seg_addr(w1);
        let mut out = [0i16; 16];

        if (flags & A_INIT) == 0 {
            let load_addr = if (flags & A_LOOP) != 0 { self.loop_addr } else { state_addr };
            let mut raw = [0u8; 32];
            bus.rdram_read(load_addr, &mut raw);
            for i in 0..16 {
                out[i] = i16::from_be_bytes([raw[i * 2], raw[i * 2 + 1]]);
            }
        }

        let mut in_pos = usize::from(self.in_buf);
        let mut out_pos = usize::from(self.out_buf);
        let mut rem = usize::from(self.count);

        for &s in &out {
            self.write_i16(out_pos, s);
            out_pos += 2;
        }

        while rem > 0 {
            let header = self.buf[in_pos & 0xFFFF];
            in_pos += 1;
            let shift = (header >> 4) & 0x0F;
            let pred = usize::from(header & 0x0F);
            let table_base = (pred * 16).min(self.adpcm_table.len().saturating_sub(16));
            let mut p0 = [0i32; 8];
            let mut p1 = [0i32; 8];
            for j in 0..8 {
                p0[j] = i32::from(self.adpcm_table[table_base + j]);
                p1[j] = i32::from(self.adpcm_table[table_base + 8 + j]);
            }

            // Unpack 4 bytes into 16 signed 2-bit residuals scaled by `1 << shift` (shift > 14 -> 0).
            let mut x = [0i32; 16];
            if shift <= 14 {
                let sh = u32::from(shift);
                for i in 0..4 {
                    let b = self.buf[(in_pos + i) & 0xFFFF];
                    for k in 0..4 {
                        let bits = (b >> (6 - k * 2)) & 0x03;
                        let s2 = (i32::from(bits) << 30) >> 30;
                        x[i * 4 + k] = s2 << sh;
                    }
                }
            }
            in_pos += 4;

            let mut l1 = i32::from(out[14]);
            let mut l2 = i32::from(out[15]);
            for j in 0..8 {
                let mut acc = p0[j] * l1 + p1[j] * l2 + (x[j] << 11);
                for k in 0..j {
                    acc += p1[j - 1 - k] * x[k];
                }
                out[j] = clamp_i16(acc >> 11);
            }
            l1 = i32::from(out[6]);
            l2 = i32::from(out[7]);
            for j in 0..8 {
                let mut acc = p0[j] * l1 + p1[j] * l2 + (x[8 + j] << 11);
                for k in 0..j {
                    acc += p1[j - 1 - k] * x[8 + k];
                }
                out[8 + j] = clamp_i16(acc >> 11);
            }

            let out_off = out_pos & 0xFFFE;
            if out_off + 32 <= self.buf.len() {
                let dst = &mut self.buf[out_off..out_off + 32];
                for (i, &s) in out.iter().enumerate() {
                    let b = s.to_be_bytes();
                    dst[i * 2] = b[0];
                    dst[i * 2 + 1] = b[1];
                }
                out_pos += 32;
            } else {
                for &s in &out {
                    self.write_i16(out_pos, s);
                    out_pos += 2;
                }
            }
            rem = rem.saturating_sub(32);
        }

        let mut save = [0u8; 32];
        for i in 0..16 {
            let b = out[i].to_be_bytes();
            save[i * 2] = b[0];
            save[i * 2 + 1] = b[1];
        }
        bus.rdram_write(state_addr, &save);
    }

    /// EAD `A_ADDMIXER` (`0x04`): saturating 1:1 addition of `in_b` into `out_b`.
    fn cmd_addmixer(&mut self, w0: u32, w1: u32) {
        let count = (((w0 >> 16) & 0xFF) as usize) << 4;
        let in_b = ((w1 >> 16) & 0xFFFF) as usize;
        let out_b = (w1 & 0xFFFF) as usize;
        let samples = count / 2;
        for i in 0..samples {
            let s_in = i32::from(self.read_i16(in_b + i * 2));
            let s_out = i32::from(self.read_i16(out_b + i * 2));
            self.write_i16(out_b + i * 2, clamp_i16(s_out + s_in));
        }
    }

    /// EAD `A_RESAMPLE_ZOH` (`0x06`): zero-order-hold pitch resampler.
    fn cmd_resample_zoh(&mut self, w0: u32, w1: u32) {
        let pitch = (w0 & 0xFFFF) << 1;
        let mut accum = w1 & 0xFFFF;
        let samples = usize::from(self.count) / 2;
        let in_base = usize::from(self.in_buf);
        let out_base = usize::from(self.out_buf);
        let max_src = (((samples as u64 * u64::from(pitch) + u64::from(accum)) >> 16) as usize) + 2;
        self.resample_scratch.clear();
        self.resample_scratch.reserve(max_src);
        for idx in 0..max_src {
            self.resample_scratch.push(i32::from(self.read_i16(in_base + idx * 2)));
        }
        for i in 0..samples {
            let idx = (accum >> 16) as usize;
            let s = self.resample_scratch.get(idx).copied().unwrap_or(0) as i16;
            self.write_i16(out_base + i * 2, s);
            accum = accum.wrapping_add(pitch);
        }
    }

    /// EAD `A_FILTER` (`0x07` in later EAD microcodes): 8-tap Q15 FIR low-pass filter.
    fn cmd_filter<B: HleBus>(&mut self, w0: u32, w1: u32, bus: &mut B) {
        let flags = ((w0 >> 16) & 0xFF) as u8;
        let addr = self.seg_addr(w1);
        if flags == 2 {
            self.ead_filter_count = (w0 & 0xFFFF) as u16;
            let mut raw = [0u8; 16];
            bus.rdram_read(addr, &mut raw);
            for i in 0..8 {
                self.ead_filter_taps[i] = i16::from_be_bytes([raw[i * 2], raw[i * 2 + 1]]);
            }
            return;
        }
        let dmem = (w0 & 0xFFFF) as usize;
        let samples = usize::from(self.ead_filter_count) / 2;
        if samples == 0 {
            return;
        }
        let mut hist = [0i16; 8];
        if (flags & A_INIT) == 0 {
            let mut raw = [0u8; 16];
            bus.rdram_read(addr, &mut raw);
            for i in 0..8 {
                hist[i] = i16::from_be_bytes([raw[i * 2], raw[i * 2 + 1]]);
            }
        }

        // Copy history (8 samples) + input samples into reusable scratch before in-place write.
        self.resample_scratch.clear();
        self.resample_scratch.reserve(samples + 8);
        for &h in &hist {
            self.resample_scratch.push(i32::from(h));
        }
        for i in 0..samples {
            self.resample_scratch.push(i32::from(self.read_i16(dmem + i * 2)));
        }

        let mut taps = [0i64; 8];
        for k in 0..8 {
            taps[k] = i64::from(self.ead_filter_taps[k]);
        }
        let src = &self.resample_scratch;
        for i in 0..samples {
            let mut acc = 0x4000i64;
            for k in 0..8 {
                acc += i64::from(src[i + 8 - k]) * taps[k];
            }
            let o = (dmem + i * 2) & 0xFFFE;
            let b = clamp_i16((acc >> 15) as i32).to_be_bytes();
            self.buf[o] = b[0];
            self.buf[o + 1] = b[1];
        }

        let mut save = [0u8; 16];
        for i in 0..8 {
            let s = src[samples + i] as i16;
            save[i * 2..i * 2 + 2].copy_from_slice(&s.to_be_bytes());
        }
        bus.rdram_write(addr, &save);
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

    /// EAD `A_HILOGAIN` (`0x0E`): scales a DMEM buffer by `gain / 16` (`gain = 0x10` is 1.0x).
    fn cmd_hilogain(&mut self, w0: u32, w1: u32) {
        let gain = i32::from(((w0 >> 16) & 0xFF) as u8);
        let count = (w0 & 0xFFFF) as usize;
        let dmem = ((w1 >> 16) & 0xFFFF) as usize;
        let samples = count / 2;
        for i in 0..samples {
            let s = i32::from(self.read_i16(dmem + i * 2));
            self.write_i16(dmem + i * 2, clamp_i16((s * gain) >> 4));
        }
    }

    /// EAD `A_INTERL` (`0x11`): takes every second `i16` sample (2:1 de-interleave / decimation).
    fn cmd_interl(&mut self, w0: u32, w1: u32) {
        let samples = (w0 & 0xFFFF) as usize;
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

    /// EAD `A_ENVMIXER` (`0x13`): linear per-8-sample volume ramp into dry L/R and wet L/R buffers.
    fn cmd_ead_envmixer(&mut self, w0: u32, w1: u32) {
        let in_b = (((w0 >> 16) & 0xFF) as usize) << 4;
        let samples = ((w0 >> 8) & 0xFF) as usize;
        let flags = (w0 & 0xFF) as u8;
        let swap_reverb = (flags & 0x01) != 0;
        let swap_lr = (flags & 0x02) != 0;
        let neg_left = (flags & 0x10) != 0;
        let neg_right = (flags & 0x20) != 0;

        let dl_b = (((w1 >> 24) & 0xFF) as usize) << 4;
        let dr_b = (((w1 >> 16) & 0xFF) as usize) << 4;
        let wl_b = (((w1 >> 8) & 0xFF) as usize) << 4;
        let wr_b = ((w1 & 0xFF) as usize) << 4;

        let mut vol_l = i32::from(self.ead_env_vol_l);
        let mut vol_r = i32::from(self.ead_env_vol_r);
        let ramp_l = i32::from(self.ead_env_ramp_l);
        let ramp_r = i32::from(self.ead_env_ramp_r);
        let wet = i32::from(self.ead_env_reverb);

        let mut i = 0usize;
        while i < samples {
            let chunk = (samples - i).min(8);
            let gl = i64::from(vol_l);
            let gr = i64::from(vol_r);
            for k in 0..chunk {
                let off = (i + k) * 2;
                let s = i64::from(self.read_i16(in_b + off));
                let mut l = ((s * gl) >> 16) as i32;
                let mut r = ((s * gr) >> 16) as i32;
                if neg_left {
                    l = -l;
                }
                if neg_right {
                    r = -r;
                }
                let (dl_s, dr_s) = if swap_lr { (r, l) } else { (l, r) };
                let dl = i32::from(self.read_i16(dl_b + off)) + dl_s;
                let dr = i32::from(self.read_i16(dr_b + off)) + dr_s;
                self.write_i16(dl_b + off, clamp_i16(dl));
                self.write_i16(dr_b + off, clamp_i16(dr));

                if wet != 0 {
                    let wl_in = if swap_reverb { dr_s } else { dl_s };
                    let wr_in = if swap_reverb { dl_s } else { dr_s };
                    let wl = i32::from(self.read_i16(wl_b + off)) + ((wl_in * wet) >> 8);
                    let wr = i32::from(self.read_i16(wr_b + off)) + ((wr_in * wet) >> 8);
                    self.write_i16(wl_b + off, clamp_i16(wl));
                    self.write_i16(wr_b + off, clamp_i16(wr));
                }
            }
            vol_l = (vol_l + ramp_l).clamp(0, 0xFFFF);
            vol_r = (vol_r + ramp_r).clamp(0, 0xFFFF);
            i += 8;
        }
    }
}

/// Executes an ABI 1 (`aspMain`) audio command list (`OSTask.type == 2`). Returns `true` if handled.
pub fn run_abi1<B: HleBus>(state: &mut AudioState, task: &OsTask, bus: &mut B) -> bool {
    run_abi1_with_env_mode(state, task, bus, false)
}

/// Executes an ABI 1 (`aspMain`) audio command list whose `A_ENVMIXER` uses signed 16.16 linear
/// envelope ramps (`f445f9aa`, used by Blast Corps and Diddy Kong Racing).
pub fn run_abi1_linear<B: HleBus>(state: &mut AudioState, task: &OsTask, bus: &mut B) -> bool {
    run_abi1_with_env_mode(state, task, bus, true)
}

fn run_abi1_with_env_mode<B: HleBus>(
    state: &mut AudioState,
    task: &OsTask,
    bus: &mut B,
    linear_env: bool,
) -> bool {
    let list_addr = task.data_ptr & 0x00FF_FFFF;
    let cmd_count = (task.data_size / 8) as usize;
    if cmd_count == 0 || cmd_count > 4096 {
        return false;
    }

    state.cmd_scratch.resize(cmd_count * 8, 0);
    bus.rdram_read(list_addr, &mut state.cmd_scratch);

    // Pre-validate that every opcode in this command list is a recognized ABI 1 opcode (`0x00..=0x0F`).
    for i in 0..cmd_count {
        if state.cmd_scratch[i * 8] > 0x0F {
            return false;
        }
    }

    state.segments = [0; 16];

    for i in 0..cmd_count {
        let off = i * 8;
        let w0 = u32::from_be_bytes([
            state.cmd_scratch[off],
            state.cmd_scratch[off + 1],
            state.cmd_scratch[off + 2],
            state.cmd_scratch[off + 3],
        ]);
        let w1 = u32::from_be_bytes([
            state.cmd_scratch[off + 4],
            state.cmd_scratch[off + 5],
            state.cmd_scratch[off + 6],
            state.cmd_scratch[off + 7],
        ]);
        match (w0 >> 24) as u8 {
            0x00 => {} // A_SPNOOP
            0x01 => state.cmd_adpcm(w0, w1, bus),
            0x02 => state.cmd_clearbuff(w0, w1),
            0x03 => state.cmd_envmixer(w0, w1, bus, linear_env),
            0x04 => state.cmd_loadbuff(w1, bus),
            0x05 => state.cmd_resample(w0, w1, bus),
            0x06 => state.cmd_savebuff(w1, bus),
            0x07 => {
                let seg = ((w1 >> 24) & 0x0F) as usize;
                state.segments[seg] = w1 & 0x00FF_FFFF;
            }
            0x08 => {
                let flags = ((w0 >> 16) & 0xFF) as u8;
                if (flags & A_AUX) != 0 {
                    state.dry_right = (w0 & 0xFFFF) as u16;
                    state.wet_left = ((w1 >> 16) & 0xFFFF) as u16;
                    state.wet_right = (w1 & 0xFFFF) as u16;
                } else {
                    state.in_buf = (w0 & 0xFFFF) as u16;
                    state.out_buf = ((w1 >> 16) & 0xFFFF) as u16;
                    state.count = (w1 & 0xFFFF) as u16;
                }
            }
            0x09 => state.cmd_setvol(w0, w1),
            0x0A => state.cmd_dmemmove(w0, w1),
            0x0B => state.cmd_loadadpcm(w0, w1, bus),
            0x0C => state.cmd_mixer(w0, w1),
            0x0D => state.cmd_interleave(w1),
            0x0E => state.cmd_polef(w0, w1, bus),
            0x0F => state.loop_addr = state.seg_addr(w1),
            _ => unreachable!(),
        }
    }
    true
}

/// Executes an ABI 2 (`n_aspMain` / N-Audio `n_abi.h`) audio command list (`OSTask.type == 2`).
///
/// N-Audio processes fixed 184-sample (`0x170`-byte) mono buffers with fixed DMEM slots
/// (`N_AL_DECODER_IN = 0x0000`, `N_AL_MAIN_L = 0x04e0`, `N_AL_MAIN_R = 0x0650`,
/// `N_AL_AUX_L = 0x07c0`, `N_AL_AUX_R = 0x0930`), eliminating `A_SETBUFF` and `A_SEGMENT`.
pub fn run_abi2<B: HleBus>(state: &mut AudioState, task: &OsTask, bus: &mut B) -> bool {
    const N_FRAME_BYTES: u16 = 0x0170; // 184 mono 16-bit samples
    const N_MAIN_L: u16 = 0x04E0;
    const N_MAIN_R: u16 = 0x0650;
    const N_AUX_L: u16 = 0x07C0;
    const N_AUX_R: u16 = 0x0930;

    let list_addr = task.data_ptr & 0x00FF_FFFF;
    let cmd_count = (task.data_size / 8) as usize;
    if cmd_count == 0 || cmd_count > 4096 {
        return false;
    }

    state.cmd_scratch.resize(cmd_count * 8, 0);
    bus.rdram_read(list_addr, &mut state.cmd_scratch);

    // Pre-validate that every opcode is a recognized N-Audio (`0x00..=0x0F`, excluding 0x07/0x08).
    for i in 0..cmd_count {
        let op = state.cmd_scratch[i * 8];
        if op > 0x0F || op == 0x07 || op == 0x08 {
            return false;
        }
    }

    state.segments = [0; 16];

    for i in 0..cmd_count {
        let off = i * 8;
        let w0 = u32::from_be_bytes([
            state.cmd_scratch[off],
            state.cmd_scratch[off + 1],
            state.cmd_scratch[off + 2],
            state.cmd_scratch[off + 3],
        ]);
        let w1 = u32::from_be_bytes([
            state.cmd_scratch[off + 4],
            state.cmd_scratch[off + 5],
            state.cmd_scratch[off + 6],
            state.cmd_scratch[off + 7],
        ]);
        match (w0 >> 24) as u8 {
            0x00 => {} // A_SPNOOP
            0x01 => {
                // n_aADPCMdec: w0 = (op<<24) | state_addr; w1 = (flags<<28) | (count<<16) | (in_off<<12) | out_dmem
                let flags = ((w1 >> 28) & 0x0F) as u8;
                let count = ((w1 >> 16) & 0x0FFF) as u16;
                let in_off = ((w1 >> 12) & 0x000F) as u16;
                let out_dmem = (w1 & 0x0FFF) as u16;
                let state_addr = w0 & 0x00FF_FFFF;
                state.in_buf = in_off;
                state.out_buf = out_dmem;
                state.count = count;
                state.cmd_adpcm(u32::from(flags) << 16, state_addr, bus);
            }
            0x02 => state.cmd_clearbuff(w0, w1),
            0x03 => {
                // n_aEnvMixer: linear per-8-sample volume ramp into MAIN_L/R + AUX_L/R (184 samples).
                let flags = ((w0 >> 16) & 0xFF) as u8;
                let state_addr = w1 & 0x00FF_FFFF;
                state.in_buf = 0x0000;
                state.out_buf = N_MAIN_L;
                state.dry_right = N_MAIN_R;
                state.wet_left = N_AUX_L;
                state.wet_right = N_AUX_R;
                state.count = N_FRAME_BYTES;
                if (flags & A_INIT) != 0 {
                    state.vol_right = (w0 & 0xFFFF) as i16;
                }
                state.cmd_envmixer_n(flags, state_addr, bus);
            }
            0x04 => {
                // n_aLoadBuffer: w0 = (op<<24) | (count<<12) | dmem; w1 = dram
                let count = ((w0 >> 12) & 0x0FFF) as usize;
                let dst = (w0 & 0x0FFF) as usize;
                if count > 0 && dst + count <= state.buf.len() {
                    bus.rdram_read(w1 & 0x00FF_FFFF, &mut state.buf[dst..dst + count]);
                }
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
                state.in_buf = in_dmem as u16;
                state.out_buf = out_dmem;
                state.count = N_FRAME_BYTES;
                state.cmd_resample((u32::from(flags) << 16) | pitch, state_addr, bus);
            }
            0x06 => {
                // n_aSaveBuffer: w0 = (op<<24) | (count<<12) | dmem; w1 = dram
                let count = ((w0 >> 12) & 0x0FFF) as usize;
                let src = (w0 & 0x0FFF) as usize;
                if count > 0 && src + count <= state.buf.len() {
                    bus.rdram_write(w1 & 0x00FF_FFFF, &state.buf[src..src + count]);
                }
            }
            0x09 => {
                // n_aSetVolume:
                //   flags=0x00: left ramp target & signed 16.16 rate
                //   flags=0x04: right ramp target & signed 16.16 rate
                //   flags=0x06: initial left vol + dry/wet gains
                let flags = ((w0 >> 16) & 0xFF) as u8;
                match flags {
                    0x00 => {
                        state.vol_tgt_left = (w0 & 0xFFFF) as i16;
                        state.vol_rate_left = w1;
                    }
                    0x04 => {
                        state.vol_tgt_right = (w0 & 0xFFFF) as i16;
                        state.vol_rate_right = w1;
                    }
                    0x06 => {
                        state.vol_left = (w0 & 0xFFFF) as i16;
                        state.vol_dry = ((w1 >> 16) & 0xFFFF) as i16;
                        state.vol_wet = (w1 & 0xFFFF) as i16;
                    }
                    _ => state.cmd_setvol(w0, w1),
                }
            }
            0x0A => state.cmd_dmemmove(w0, w1),
            0x0B => state.cmd_loadadpcm(w0, w1, bus),
            0x0C => {
                // n_aMix: fixed 184-sample block unless count byte (w0[23..16]) is non-zero.
                let cnt_hi = ((w0 >> 16) & 0xFF) as u16;
                state.count = if cnt_hi == 0 { N_FRAME_BYTES } else { cnt_hi << 4 };
                state.cmd_mixer(w0, w1);
            }
            0x0D => {
                // n_aInterleave: interleaves MAIN_L (0x04e0) and MAIN_R (0x0650) into 0x0000.
                state.out_buf = 0x0000;
                state.count = N_FRAME_BYTES;
                state.cmd_interleave((u32::from(N_MAIN_L) << 16) | u32::from(N_MAIN_R));
            }
            0x0E => {
                // n_aPoleFilter is a no-op in standard retail `n_aspMain` (verified against LLE
                // RDRAM across Banjo-Kazooie, Army Men, BattleTanx, and Sesame Street).
            }
            0x0F => state.loop_addr = w1 & 0x00FF_FFFF,
            _ => unreachable!(),
        }
    }
    true
}

/// Executes a Nintendo EAD Audio ABI command list (`OSTask.type == 2`).
///
/// Covers both early EAD microcodes (`early = true`: Mario Kart 64, Star Fox 64, where `0x07` is
/// `A_SEGMENT` and `0x0D` reads its output/count from `A_SETBUFF`) and later EAD microcodes
/// (`early = false`: F-Zero X, Ocarina of Time, Majora's Mask, Yoshi's Story, Pokemon Stadium 2,
/// where `0x07` is `A_FILTER` and `0x0D` encodes output/count inline).
pub fn run_ead<B: HleBus>(state: &mut AudioState, task: &OsTask, bus: &mut B, early: bool) -> bool {
    let list_addr = task.data_ptr & 0x00FF_FFFF;
    let cmd_count = (task.data_size / 8) as usize;
    if cmd_count == 0 || cmd_count > 4096 {
        return false;
    }

    state.cmd_scratch.resize(cmd_count * 8, 0);
    bus.rdram_read(list_addr, &mut state.cmd_scratch);

    // Pre-validate that every opcode is a recognized EAD Audio ABI opcode (`0x00..=0x16`,
    // excluding unused slots `0x03` and `0x10`).
    for i in 0..cmd_count {
        let op = state.cmd_scratch[i * 8];
        if op > 0x16 || op == 0x03 || op == 0x10 {
            return false;
        }
    }

    state.segments = [0; 16];

    for i in 0..cmd_count {
        let off = i * 8;
        let w0 = u32::from_be_bytes([
            state.cmd_scratch[off],
            state.cmd_scratch[off + 1],
            state.cmd_scratch[off + 2],
            state.cmd_scratch[off + 3],
        ]);
        let w1 = u32::from_be_bytes([
            state.cmd_scratch[off + 4],
            state.cmd_scratch[off + 5],
            state.cmd_scratch[off + 6],
            state.cmd_scratch[off + 7],
        ]);
        match (w0 >> 24) as u8 {
            0x00 => {} // A_SPNOOP
            0x01 => {
                let flags = ((w0 >> 16) & 0xFF) as u8;
                if (flags & 0x04) != 0 {
                    state.cmd_adpcm2(w0, w1, bus);
                } else {
                    state.cmd_adpcm(w0, w1, bus);
                }
            }
            0x02 => state.cmd_clearbuff(w0, w1),
            0x04 => state.cmd_addmixer(w0, w1),
            0x05 => state.cmd_resample(w0, w1, bus),
            0x06 => state.cmd_resample_zoh(w0, w1),
            0x07 => {
                if early {
                    let seg = ((w1 >> 24) & 0x0F) as usize;
                    state.segments[seg] = w1 & 0x00FF_FFFF;
                } else {
                    state.cmd_filter(w0, w1, bus);
                }
            }
            0x08 => {
                state.in_buf = (w0 & 0xFFFF) as u16;
                state.out_buf = ((w1 >> 16) & 0xFFFF) as u16;
                state.count = (w1 & 0xFFFF) as u16;
            }
            0x09 => state.cmd_duplicate(w0, w1),
            0x0A => state.cmd_dmemmove(w0, w1),
            0x0B => state.cmd_loadadpcm(w0, w1, bus),
            0x0C => {
                state.count = (((w0 >> 16) & 0xFF) as u16) << 4;
                state.cmd_mixer(w0, w1);
            }
            0x0D => {
                if !early {
                    state.count = (((w0 >> 16) & 0xFF) as u16) << 4;
                    state.out_buf = (w0 & 0xFFFF) as u16;
                }
                state.cmd_interleave(w1);
            }
            0x0E => state.cmd_hilogain(w0, w1),
            0x0F => state.loop_addr = state.seg_addr(w1),
            0x11 => state.cmd_interl(w0, w1),
            0x12 => {
                state.ead_env_reverb = ((w0 >> 16) & 0xFF) as u8;
                state.ead_env_ramp_l = ((w1 >> 16) & 0xFFFF) as i16;
                state.ead_env_ramp_r = (w1 & 0xFFFF) as i16;
            }
            0x13 => state.cmd_ead_envmixer(w0, w1),
            0x14 => {
                let count = (((w0 >> 16) & 0xFF) as usize) << 4;
                let dst = (w0 & 0xFFFF) as usize;
                if count > 0 && dst + count <= state.buf.len() {
                    let dram = state.seg_addr(w1);
                    bus.rdram_read(dram, &mut state.buf[dst..dst + count]);
                }
            }
            0x15 => {
                let count = (((w0 >> 16) & 0xFF) as usize) << 4;
                let src = (w0 & 0xFFFF) as usize;
                if count > 0 && src + count <= state.buf.len() {
                    let dram = state.seg_addr(w1);
                    bus.rdram_write(dram, &state.buf[src..src + count]);
                }
            }
            0x16 => {
                state.ead_env_vol_l = ((w1 >> 16) & 0xFFFF) as u16;
                state.ead_env_vol_r = (w1 & 0xFFFF) as u16;
            }
            _ => unreachable!(),
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockAudioBus {
        ram: Vec<u8>,
    }

    impl MockAudioBus {
        fn new() -> Self {
            Self { ram: vec![0; 0x10000] }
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

        let task = OsTask { task_type: 2, data_ptr: 0x1000, data_size: 64, ..OsTask::default() };
        let mut st = AudioState::default();
        assert!(run_abi1(&mut st, &task, &mut bus));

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

        let task = OsTask { task_type: 2, data_ptr: 0x1000, data_size: 40, ..OsTask::default() };
        let mut st = AudioState::default();
        assert!(run_abi1(&mut st, &task, &mut bus));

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

        let task = OsTask { task_type: 2, data_ptr: 0x1000, data_size: 32, ..OsTask::default() };
        let mut st = AudioState::default();
        assert!(run_abi1_linear(&mut st, &task, &mut bus));

        // Linear ramp must step from 10640 down to ~10618 over 8 samples, NOT collapse to 0.
        let end_l = bus.read_i16(0x300E);
        assert!((end_l - 10618).abs() <= 2, "expected linear ramp end ~10618, got {end_l}");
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

        let task = OsTask { task_type: 2, data_ptr: 0x1000, data_size: 64, ..OsTask::default() };
        let mut st = AudioState::default();
        assert!(run_ead(&mut st, &task, &mut bus, false));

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

        let task = OsTask { task_type: 2, data_ptr: 0x1000, data_size: 40, ..OsTask::default() };
        let mut st = AudioState::default();
        assert!(run_ead(&mut st, &task, &mut bus, false));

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
        // First pass (flags=1 init): hist=[0;8], so sample 0 = 500, samples 1..8 = 1000.
        // Second pass (flags=0 cont): hist=[1000;8], so all samples = 1000.
        bus.write_u64(0x1000, 0x1401_0500_0000_2100); // A_LOADBUFF 16 bytes -> 0x0500
        bus.write_u64(0x1008, 0x0702_0010_0000_2000); // A_FILTER load taps, count=16
        bus.write_u64(0x1010, 0x0701_0500_0000_2200); // A_FILTER init on 0x0500, state=0x2200
        bus.write_u64(0x1018, 0x1501_0500_0000_3000); // A_SAVEBUFF -> 0x3000
        bus.write_u64(0x1020, 0x1401_0500_0000_2100); // reload 1000s
        bus.write_u64(0x1028, 0x0700_0500_0000_2200); // A_FILTER continuation
        bus.write_u64(0x1030, 0x1501_0500_0000_3100); // A_SAVEBUFF -> 0x3100

        let task = OsTask { task_type: 2, data_ptr: 0x1000, data_size: 56, ..OsTask::default() };
        let mut st = AudioState::default();
        assert!(run_ead(&mut st, &task, &mut bus, false));

        assert_eq!(bus.read_i16(0x3000), 500);
        assert_eq!(bus.read_i16(0x3002), 1000);
        assert_eq!(bus.read_i16(0x3100), 1000);
        assert_eq!(bus.read_i16(0x220E), 1000);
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

        let task = OsTask { task_type: 2, data_ptr: 0x1000, data_size: 24, ..OsTask::default() };
        let mut st = AudioState::default();
        assert!(run_ead(&mut st, &task, &mut bus, true));

        assert_eq!(bus.read_i16(0x3000), 100);
        assert_eq!(bus.read_i16(0x3002), 300);
        assert_eq!(bus.read_i16(0x3004), 500);
        assert_eq!(bus.read_i16(0x3006), 700);
    }
}
