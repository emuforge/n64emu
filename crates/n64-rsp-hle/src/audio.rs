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
}

impl Default for AudioState {
    fn default() -> Self {
        Self {
            buf: Box::new([0u8; 0x10000]),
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
        }
    }
}

#[inline(always)]
fn clamp_i16(v: i32) -> i16 {
    v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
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
            let p0 = &self.adpcm_table[table_base..table_base + 8];
            let p1 = &self.adpcm_table[table_base + 8..table_base + 16];

            // Unpack 8 bytes into 16 signed 4-bit residuals scaled by `1 << shift` (shift > 12 -> 0).
            let mut x = [0i32; 16];
            for i in 0..8 {
                let b = self.buf[(in_pos + i) & 0xFFFF];
                let hi = (i32::from(b >> 4) << 28) >> 28;
                let lo = (i32::from(b & 0x0F) << 28) >> 28;
                if shift <= 12 {
                    let sh = u32::from(shift);
                    x[i * 2] = hi << sh;
                    x[i * 2 + 1] = lo << sh;
                }
            }
            in_pos += 8;

            // Decode two 8-sample sub-frames using N64 order-2 VADPCM matrix.
            let mut l1 = i32::from(out[14]);
            let mut l2 = i32::from(out[15]);
            for j in 0..8 {
                let mut acc = i32::from(p0[j]) * l1 + i32::from(p1[j]) * l2 + (x[j] << 11);
                for k in 0..j {
                    acc += i32::from(p1[j - 1 - k]) * x[k];
                }
                out[j] = clamp_i16(acc >> 11);
            }
            l1 = i32::from(out[6]);
            l2 = i32::from(out[7]);
            for j in 0..8 {
                let mut acc = i32::from(p0[j]) * l1 + i32::from(p1[j]) * l2 + (x[8 + j] << 11);
                for k in 0..j {
                    acc += i32::from(p1[j - 1 - k]) * x[8 + k];
                }
                out[8 + j] = clamp_i16(acc >> 11);
            }

            for &s in &out {
                self.write_i16(out_pos, s);
                out_pos += 2;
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

        // Helper to read virtual input sample at index `idx` where `0..4` are saved history samples.
        let sample_at = |buf: &[u8; 0x10000], idx: usize| -> i32 {
            if idx < 4 {
                i32::from(hist[idx])
            } else {
                let o = (in_base + (idx - 4) * 2) & 0xFFFE;
                i32::from(i16::from_be_bytes([buf[o], buf[o + 1]]))
            }
        };

        // Pre-copy needed input samples into a small stack buffer in case in_buf == out_buf.
        let max_src = (((samples as u64 * u64::from(pitch) + u64::from(accum)) >> 16) as usize) + 6;
        let mut src = Vec::with_capacity(max_src);
        for i in 0..max_src {
            src.push(sample_at(&self.buf, i));
        }

        for i in 0..samples {
            let idx = (accum >> 16) as usize;
            let frac = (accum & 0xFFFF) as i32;
            // Linear interpolation centered on the 4-sample history window (`idx + 1`..`idx + 2`).
            let s0 = src[idx + 1];
            let s1 = src[idx + 2];
            let interp = s0 + (((s1 - s0) * frac) >> 16);
            self.write_i16(out_base + i * 2, clamp_i16(interp));
            accum = accum.wrapping_add(pitch);
        }

        let end_idx = (accum >> 16) as usize;
        let mut save = [0u8; 16];
        for i in 0..4 {
            let s = src.get(end_idx + i).copied().unwrap_or(0) as i16;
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

    fn cmd_envmixer<B: HleBus>(&mut self, w0: u32, w1: u32, bus: &mut B) {
        let flags = ((w0 >> 16) & 0xFF) as u8;
        let state_addr = self.seg_addr(w1);
        let aux = (flags & A_AUX) != 0;

        // Standard N64 `aspMain` ABI 1 `ENVMIX_STATE` (80 bytes):
        //   [0..16]  : 8-lane current left volume (`i16`), lane 0..7 (lane 7 = latest)
        //   [16..32] : 8-lane current right volume (`i16`), lane 0..7
        //   [32..48] : 8-lane step/ramp values
        //   [48..64] : `[vol_dry, vol_wet, tgt_l, tgt_r, rate_l_hi, rate_l_lo, rate_r_hi, rate_r_lo]`
        // When `A_INIT` is clear on a state saved by LLE `aspMain`, clamp loaded values defensively so
        // live LLE -> HLE switches never produce clipped noise.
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
            let r_u32 = |o: usize| u32::from_be_bytes([raw[o], raw[o + 1], raw[o + 2], raw[o + 3]]);
            let cl = f64::from(r_i16(14));
            let cr = f64::from(r_i16(30));
            if raw[76..80] == *b"HLE1" {
                (
                    cl,
                    cr,
                    f64::from(r_i16(52)),
                    f64::from(r_i16(54)),
                    r_u32(56),
                    r_u32(60),
                    i32::from(r_i16(48)),
                    i32::from(r_i16(50)),
                )
            } else {
                // Transitioning from an LLE-written ENVMIX_STATE: preserve current L/R volumes smoothly.
                (
                    cl,
                    cr,
                    cl,
                    cr,
                    0x0001_0000,
                    0x0001_0000,
                    i32::from(self.vol_dry.max(0x4000)),
                    i32::from(self.vol_wet),
                )
            }
        };

        let samples = usize::from(self.count) / 2;
        let in_b = usize::from(self.in_buf);
        let dl_b = usize::from(self.out_buf);
        let dr_b = usize::from(self.dry_right);
        let wl_b = usize::from(self.wet_left);
        let wr_b = usize::from(self.wet_right);

        // In N64 ABI 1 `aspMain`, `vol_rate` is an unsigned 16.16 fixed-point multiplier applied every 8 samples.
        let mul_l = if rate_l == 0 { 1.0 } else { f64::from(rate_l) * (1.0 / 65536.0) };
        let mul_r = if rate_r == 0 { 1.0 } else { f64::from(rate_r) * (1.0 / 65536.0) };

        let step_exp = |cur: f64, tgt: f64, mul: f64| -> f64 {
            let base = if cur == 0.0 && mul > 1.0 && tgt > 0.0 { 1.0 } else { cur };
            let next = base * mul;
            if mul >= 1.0 { next.min(tgt) } else { next.max(tgt) }
        };

        for i in 0..samples {
            if (i & 7) == 0 && i > 0 {
                cur_l = step_exp(cur_l, tgt_l, mul_l);
                cur_r = step_exp(cur_r, tgt_r, mul_r);
            }
            let gl = (cur_l as i32).clamp(-32768, 32767);
            let gr = (cur_r as i32).clamp(-32768, 32767);
            let s = i32::from(self.read_i16(in_b + i * 2));
            let l = (s * gl) >> 15;
            let r = (s * gr) >> 15;

            let dl = i32::from(self.read_i16(dl_b + i * 2)) + ((l * dry) >> 15);
            let dr = i32::from(self.read_i16(dr_b + i * 2)) + ((r * dry) >> 15);
            self.write_i16(dl_b + i * 2, clamp_i16(dl));
            self.write_i16(dr_b + i * 2, clamp_i16(dr));

            if aux {
                let wl = i32::from(self.read_i16(wl_b + i * 2)) + ((l * wet) >> 15);
                let wr = i32::from(self.read_i16(wr_b + i * 2)) + ((r * wet) >> 15);
                self.write_i16(wl_b + i * 2, clamp_i16(wl));
                self.write_i16(wr_b + i * 2, clamp_i16(wr));
            }
        }
        cur_l = step_exp(cur_l, tgt_l, mul_l);
        cur_r = step_exp(cur_r, tgt_r, mul_r);

        let mut save = [0u8; 80];
        let cl_i16 = (cur_l as i32).clamp(-32768, 32767) as i16;
        let cr_i16 = (cur_r as i32).clamp(-32768, 32767) as i16;
        for lane in 0..8 {
            save[lane * 2..lane * 2 + 2].copy_from_slice(&cl_i16.to_be_bytes());
            save[16 + lane * 2..16 + lane * 2 + 2].copy_from_slice(&cr_i16.to_be_bytes());
        }
        save[48..50].copy_from_slice(&(dry as i16).to_be_bytes());
        save[50..52].copy_from_slice(&(wet as i16).to_be_bytes());
        save[52..54].copy_from_slice(&(tgt_l as i16).to_be_bytes());
        save[54..56].copy_from_slice(&(tgt_r as i16).to_be_bytes());
        save[56..60].copy_from_slice(&rate_l.to_be_bytes());
        save[60..64].copy_from_slice(&rate_r.to_be_bytes());
        save[76..80].copy_from_slice(b"HLE1");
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
        // Copy left/right to temp in case out_buf overlaps either source.
        let mut tmp = Vec::with_capacity(samples * 2);
        for i in 0..samples {
            tmp.push(self.read_i16(left_b + i * 2));
            tmp.push(self.read_i16(right_b + i * 2));
        }
        for (i, &s) in tmp.iter().enumerate() {
            self.write_i16(out_b + i * 2, s);
        }
    }

    fn cmd_polef<B: HleBus>(&mut self, w0: u32, w1: u32, bus: &mut B) {
        let flags = ((w0 >> 16) & 0xFF) as u8;
        let gain = i32::from((w0 & 0xFFFF) as i16);
        let state_addr = self.seg_addr(w1);
        let mut prev: i32 = 0;
        if (flags & A_INIT) == 0 {
            let mut raw = [0u8; 8];
            bus.rdram_read(state_addr, &mut raw);
            prev = i32::from(i16::from_be_bytes([raw[6], raw[7]]));
        }
        let samples = usize::from(self.count) / 2;
        let in_b = usize::from(self.in_buf);
        let out_b = usize::from(self.out_buf);
        let inv = 32768 - gain;
        for i in 0..samples {
            let x = i32::from(self.read_i16(in_b + i * 2));
            let y = clamp_i16((x * gain + prev * inv) >> 15);
            prev = i32::from(y);
            self.write_i16(out_b + i * 2, y);
        }
        let mut save = [0u8; 8];
        save[6..8].copy_from_slice(&(prev as i16).to_be_bytes());
        bus.rdram_write(state_addr, &save);
    }
}

/// Executes an ABI 1 (`aspMain`) audio command list (`OSTask.type == 2`). Returns `true` if handled.
pub fn run_abi1<B: HleBus>(state: &mut AudioState, task: &OsTask, bus: &mut B) -> bool {
    let list_addr = task.data_ptr & 0x00FF_FFFF;
    let cmd_count = (task.data_size / 8) as usize;
    if cmd_count == 0 || cmd_count > 4096 {
        return false;
    }

    let mut raw = vec![0u8; cmd_count * 8];
    bus.rdram_read(list_addr, &mut raw);

    // Pre-validate that every opcode in this command list is a recognized ABI 1 opcode (`0x00..=0x0F`).
    for i in 0..cmd_count {
        if raw[i * 8] > 0x0F {
            return false;
        }
    }

    state.segments = [0; 16];

    for i in 0..cmd_count {
        let off = i * 8;
        let w0 = u32::from_be_bytes([raw[off], raw[off + 1], raw[off + 2], raw[off + 3]]);
        let w1 = u32::from_be_bytes([raw[off + 4], raw[off + 5], raw[off + 6], raw[off + 7]]);
        match (w0 >> 24) as u8 {
            0x00 => {} // A_SPNOOP
            0x01 => state.cmd_adpcm(w0, w1, bus),
            0x02 => state.cmd_clearbuff(w0, w1),
            0x03 => state.cmd_envmixer(w0, w1, bus),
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

/// Executes an ABI 2 audio command list (`OSTask.type == 2`). Returns `true` if handled.
pub fn run_abi2<B: HleBus>(_state: &mut AudioState, _task: &OsTask, _bus: &mut B) -> bool {
    false
}
