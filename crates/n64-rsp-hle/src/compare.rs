//! **Per-task zero-drift RSP HLE vs LLE comparator (developer diagnostics).**
//!
//! Compares graphics RDP command streams and audio RDRAM PCM outputs produced by [`crate::RspHle`]
//! against the exact LLE RSP output for the same `OSTask` snapshot, with zero timing drift.

use crate::UcodeKind;

/// Decoded summary of a single RDP triangle command (`0x08..=0x0F`).
#[derive(Clone, Copy, Debug)]
struct TriSummary {
    op: u8,
    yh: f32,
    yl: f32,
    xh: f32,
    rgba: Option<[f32; 4]>,
    st: Option<[f32; 2]>,
    z: Option<f32>,
}

/// Summary of one batch of triangles between consecutive non-triangle RDP commands.
#[derive(Clone, Debug, Default)]
struct BatchSummary {
    count: usize,
    op_mask: u8,
    min_rgba: [f32; 4],
    max_rgba: [f32; 4],
    has_rgba: bool,
    min_y: f32,
    max_y: f32,
    min_x: f32,
    max_x: f32,
    min_st: [f32; 2],
    max_st: [f32; 2],
    has_st: bool,
    min_z: f32,
    max_z: f32,
    has_z: bool,
}

impl BatchSummary {
    fn push(&mut self, t: TriSummary) {
        if self.count == 0 {
            self.min_y = t.yh;
            self.max_y = t.yl;
            self.min_x = t.xh;
            self.max_x = t.xh;
        } else {
            self.min_y = self.min_y.min(t.yh);
            self.max_y = self.max_y.max(t.yl);
            self.min_x = self.min_x.min(t.xh);
            self.max_x = self.max_x.max(t.xh);
        }
        self.count += 1;
        self.op_mask |= 1u8 << (t.op & 7);
        if let Some(rgba) = t.rgba {
            if !self.has_rgba {
                self.min_rgba = rgba;
                self.max_rgba = rgba;
                self.has_rgba = true;
            } else {
                for i in 0..4 {
                    self.min_rgba[i] = self.min_rgba[i].min(rgba[i]);
                    self.max_rgba[i] = self.max_rgba[i].max(rgba[i]);
                }
            }
        }
        if let Some(st) = t.st {
            if !self.has_st {
                self.min_st = st;
                self.max_st = st;
                self.has_st = true;
            } else {
                for i in 0..2 {
                    self.min_st[i] = self.min_st[i].min(st[i]);
                    self.max_st[i] = self.max_st[i].max(st[i]);
                }
            }
        }
        if let Some(z) = t.z {
            if !self.has_z {
                self.min_z = z;
                self.max_z = z;
                self.has_z = true;
            } else {
                self.min_z = self.min_z.min(z);
                self.max_z = self.max_z.max(z);
            }
        }
    }
}

/// Parsed RDP command stream split into non-triangle state commands and interleaved triangle batches.
struct ParsedStream {
    /// Non-triangle state commands `(op, word0, opt_word1)` excluding `NoOp` and `Sync*`.
    state: Vec<(u8, u64, u64)>,
    /// Triangle batches: `batches[k]` holds triangles preceding `state[k]` (`batches.len() == state.len() + 1`).
    batches: Vec<BatchSummary>,
    /// Total triangles in the stream.
    total_tris: usize,
    /// Number of `DP_FULL_SYNC` (`0x29`) commands seen.
    full_syncs: usize,
}

#[inline]
fn s14(v: u64) -> f32 {
    let x = (v & 0x3FFF) as i32;
    let signed = if x >= 8192 { x - 16384 } else { x };
    (signed as f32) * 0.25
}

#[inline]
fn s32_fixed(v: u64) -> f32 {
    ((v as u32) as i32 as f32) * (1.0 / 65536.0)
}

#[inline]
fn unpack4(wi: u64, wf: u64) -> [f32; 4] {
    let ch = |shift: u32| -> f32 {
        let int_part = ((wi >> shift) & 0xFFFF) as u32;
        let frac_part = ((wf >> shift) & 0xFFFF) as u32;
        let fixed = ((int_part << 16) | frac_part) as i32;
        (fixed as f32) * (1.0 / 65536.0)
    };
    [ch(48), ch(32), ch(16), ch(0)]
}

fn decode_tri(op: u8, words: &[u64]) -> Option<TriSummary> {
    if words.len() < 4 {
        return None;
    }
    let w0 = words[0];
    let yl = s14(w0 >> 32).clamp(0.0, 240.0);
    let yh = s14(w0).clamp(0.0, 240.0);
    let xh = s32_fixed(words[2] >> 32).clamp(0.0, 320.0);
    let xl = s32_fixed(words[1] >> 32);
    let dxh = s32_fixed(words[2] & 0xFFFF_FFFF);
    let xm = s32_fixed(words[3] >> 32);
    let dxm = s32_fixed(words[3] & 0xFFFF_FFFF);
    let dxl = s32_fixed(words[1] & 0xFFFF_FFFF);
    let ym = s14(w0 >> 16);
    let yh_raw = s14(w0);
    let yl_raw = s14(w0 >> 32);
    let py = (yh_raw + yl_raw) * 0.5;
    let yh_i = yh_raw.floor();
    let x_maj = s32_fixed(words[2] >> 32) + (py - yh_i) * dxh;
    let x_min = if py < ym { xm + (py - yh_i) * dxm } else { xl + (py - ym) * dxl };
    let px = (x_maj + x_min) * 0.5;
    let dy_e = py - yh_i;
    let dx_e = px - x_maj;
    let mut idx = 4usize;
    let rgba = if (op & 4) != 0 {
        if words.len() < idx + 8 {
            return None;
        }
        let b = unpack4(words[idx], words[idx + 2]);
        let dx = unpack4(words[idx + 1], words[idx + 3]);
        let de = unpack4(words[idx + 4], words[idx + 6]);
        // Evaluate RGBA at the triangle's interior vertical midpoint so flat-top quad
        // vertex tie-breaking (`v0.y == v1.y`) does not produce false-positive base diffs.
        let mut c = [0.0f32; 4];
        for k in 0..4 {
            c[k] = b[k] + dy_e * de[k] + dx_e * dx[k];
        }
        idx += 8;
        Some(c)
    } else {
        None
    };
    let st = if (op & 2) != 0 {
        if words.len() < idx + 8 {
            return None;
        }
        let b = unpack4(words[idx], words[idx + 2]);
        let dx = unpack4(words[idx + 1], words[idx + 3]);
        let de = unpack4(words[idx + 4], words[idx + 6]);
        let sw = b[0] + dy_e * de[0] + dx_e * dx[0];
        let tw = b[1] + dy_e * de[1] + dx_e * dx[1];
        let w = (b[2] + dy_e * de[2] + dx_e * dx[2]) / 32768.0;
        idx += 8;
        if w.abs() > 1e-4 {
            let s = (sw / w) / 32.0;
            let t = (tw / w) / 32.0;
            if s.is_finite() && t.is_finite() && s.abs() < 4096.0 && t.abs() < 4096.0 {
                Some([s, t])
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };
    let z = if (op & 1) != 0 {
        if words.len() < idx + 2 {
            return None;
        }
        let zb = s32_fixed(words[idx] >> 32);
        let dzdx = s32_fixed(words[idx] & 0xFFFF_FFFF);
        let dzde = s32_fixed(words[idx + 1] >> 32);
        let zv = (zb + dy_e * dzde + dx_e * dzdx).clamp(0.0, 32767.0);
        Some(zv)
    } else {
        None
    };
    Some(TriSummary { op, yh, yl, xh, rgba, st, z })
}

fn parse_stream(words: &[u64], lens: &[u8], stop_after_syncs: Option<usize>) -> ParsedStream {
    let mut state = Vec::new();
    let mut batches = vec![BatchSummary::default()];
    let mut total_tris = 0usize;
    let mut full_syncs = 0usize;
    let mut off = 0usize;
    for &len in lens {
        let n = usize::from(len);
        if n == 0 || off + n > words.len() {
            break;
        }
        let cmd = &words[off..off + n];
        off += n;
        let op = ((cmd[0] >> 56) & 0x3F) as u8;
        if op == 0x29 {
            full_syncs += 1;
            if let Some(limit) = stop_after_syncs
                && full_syncs >= limit
            {
                break;
            }
        } else if (0x08..=0x0F).contains(&op) {
            if let Some(t) = decode_tri(op, cmd) {
                if let Some(b) = batches.last_mut() {
                    b.push(t);
                }
                total_tris += 1;
            }
        } else if !matches!(op, 0x00 | 0x26 | 0x27 | 0x28) {
            // Skip NoOp and Sync* commands; normalize benign hardware-ignored bits:
            // - SetOtherMode (0x2F): low 8 bits of upper word (dither/reserved defaults)
            // - SetTimg/SetZimg/SetCimg (0x3D..=0x3F): bits 24..31 of RDRAM address (RDP is 24-bit)
            let mut w0 = cmd[0];
            if op == 0x2F {
                w0 &= !0x0000_00FF_0000_0000;
            } else if (0x3D..=0x3F).contains(&op) {
                w0 &= !0x0000_0000_FF00_0000;
            }
            let w1 = if cmd.len() > 1 { cmd[1] } else { 0 };
            state.push((op, w0, w1));
            batches.push(BatchSummary::default());
        }
    }
    ParsedStream { state, batches, total_tris, full_syncs }
}

/// Aggregated graphics and audio HLE vs LLE comparison statistics across a run.
#[derive(Clone, Debug, Default)]
pub struct CompareStats {
    /// Graphics tasks compared (HLE handled and LLE completed).
    pub gfx_tasks: u64,
    /// Graphics tasks whose non-triangle RDP state sequences aligned cleanly.
    pub gfx_aligned_tasks: u64,
    /// Graphics tasks that fell back to LLE (not compared).
    pub gfx_fallback_tasks: u64,
    /// Graphics tasks with at least one non-triangle state command difference.
    pub state_diff_tasks: u64,
    /// Total non-triangle state command differences across all tasks.
    pub state_diffs: u64,
    /// First non-triangle state command mismatch `(task_idx, lle_op, hle_op, lle_w0, hle_w0, lle_w1, hle_w1)`.
    pub first_state_diff: Option<(u64, u8, u8, u64, u64, u64, u64)>,
    /// Total triangles emitted by LLE across compared graphics tasks.
    pub tri_lle: u64,
    /// Total triangles emitted by HLE across compared graphics tasks.
    pub tri_hle: u64,
    /// Sum of `|lle_batch_count - hle_batch_count|` across aligned batches.
    pub tri_batch_count_diffs: u64,
    /// Aligned batches where triangle op flags (shade/tex/zbuf) differed.
    pub tri_op_diffs: u64,
    /// Maximum clamped R/G/B shade channel difference across aligned batches (0..255).
    pub max_rgb_diff: f32,
    /// Maximum unclamped R/G/B extrapolation difference (catches thin-triangle slope blowups).
    pub max_raw_rgb_diff: f32,
    /// Maximum clamped shade alpha (fog / vertex alpha) difference across aligned batches (0..255).
    pub max_a_diff: f32,
    /// Maximum screen-space bounding box difference (pixels) across aligned batches.
    pub max_bbox_diff: f32,
    /// Maximum texel S/T range difference across aligned textured batches.
    pub max_st_diff: f32,
    /// Maximum midpoint screen-space Z difference across aligned Z-buffered batches (0..32767).
    pub max_z_diff: f32,
    /// Task index with the largest `max_rgb_diff.max(max_a_diff)`.
    pub worst_shade_task: u64,
    /// Microcode kind of `worst_shade_task`.
    pub worst_shade_kind: Option<UcodeKind>,
    /// Audio tasks compared.
    pub audio_tasks: u64,
    /// Audio tasks that fell back to LLE.
    pub audio_fallback_tasks: u64,
    /// Total `i16` PCM samples compared across audio tasks (writes >= 128 bytes).
    pub audio_samples: u64,
    /// Maximum absolute `i16` PCM sample difference.
    pub audio_max_diff: i32,
    /// Sum of squared sample differences (for global RMS).
    pub audio_sq_err: f64,
    /// Audio tasks with RMS sample error > 500 or max diff > 4000.
    pub audio_bad_tasks: u64,
}

impl CompareStats {
    /// Compares one graphics task's LLE vs HLE RDP command streams and accumulates statistics.
    pub fn record_gfx_task(
        &mut self,
        kind: UcodeKind,
        lle_words: &[u64],
        lle_lens: &[u8],
        hle_words: &[u64],
        hle_lens: &[u8],
    ) {
        let task_idx = self.gfx_tasks;
        self.gfx_tasks += 1;

        let hle = parse_stream(hle_words, hle_lens, None);
        // Stop reading LLE after the same number of `DP_FULL_SYNC` commands that HLE emitted so
        // CPU-direct `osDpSetNextBuffer` clears submitted between RSP tasks (e.g. Killer Instinct Gold)
        // do not pollute the completed RSP task's comparison.
        let lle = parse_stream(
            lle_words,
            lle_lens,
            if hle.full_syncs > 0 { Some(hle.full_syncs) } else { None },
        );
        self.tri_lle += lle.total_tris as u64;
        self.tri_hle += hle.total_tris as u64;

        let mut task_state_diffs = 0u64;
        let min_state = lle.state.len().min(hle.state.len());
        for i in 0..min_state {
            if lle.state[i] != hle.state[i] {
                task_state_diffs += 1;
                if self.first_state_diff.is_none() {
                    self.first_state_diff = Some((
                        task_idx,
                        lle.state[i].0,
                        hle.state[i].0,
                        lle.state[i].1,
                        hle.state[i].1,
                        lle.state[i].2,
                        hle.state[i].2,
                    ));
                }
            }
        }
        if lle.state.len() != hle.state.len() {
            let extra = lle.state.len().abs_diff(hle.state.len()) as u64;
            task_state_diffs += extra;
            if self.first_state_diff.is_none() {
                let (lo, lw0, lw1) = lle.state.get(min_state).copied().unwrap_or((0, 0, 0));
                let (ho, hw0, hw1) = hle.state.get(min_state).copied().unwrap_or((0, 0, 0));
                self.first_state_diff = Some((task_idx, lo, ho, lw0, hw0, lw1, hw1));
            }
        }
        if task_state_diffs > 0 {
            self.state_diff_tasks += 1;
            self.state_diffs += task_state_diffs;
        }

        if lle.state.len() != hle.state.len() {
            return;
        }
        self.gfx_aligned_tasks += 1;

        let prev_worst = self.max_rgb_diff.max(self.max_a_diff);
        for (bl, bh) in lle.batches.iter().zip(hle.batches.iter()) {
            if bl.count == 0 && bh.count == 0 {
                continue;
            }
            self.tri_batch_count_diffs += bl.count.abs_diff(bh.count) as u64;
            if bl.count == 0 || bh.count == 0 {
                continue;
            }
            if bl.op_mask != bh.op_mask {
                self.tri_op_diffs += 1;
            }
            if bl.has_rgba && bh.has_rgba {
                let mut batch_rgb = 0.0f32;
                for ch in 0..3 {
                    let raw_d = (bl.min_rgba[ch] - bh.min_rgba[ch])
                        .abs()
                        .max((bl.max_rgba[ch] - bh.max_rgba[ch]).abs());
                    if raw_d > self.max_raw_rgb_diff {
                        self.max_raw_rgb_diff = raw_d;
                    }
                    let d = (bl.min_rgba[ch].clamp(0.0, 255.0) - bh.min_rgba[ch].clamp(0.0, 255.0))
                        .abs()
                        .max(
                            (bl.max_rgba[ch].clamp(0.0, 255.0) - bh.max_rgba[ch].clamp(0.0, 255.0))
                                .abs(),
                        );
                    batch_rgb = batch_rgb.max(d);
                    if d > self.max_rgb_diff {
                        self.max_rgb_diff = d;
                    }
                }
                let da = (bl.min_rgba[3].clamp(0.0, 255.0) - bh.min_rgba[3].clamp(0.0, 255.0))
                    .abs()
                    .max(
                        (bl.max_rgba[3].clamp(0.0, 255.0) - bh.max_rgba[3].clamp(0.0, 255.0)).abs(),
                    );
                if da > self.max_a_diff {
                    self.max_a_diff = da;
                }
            }
            let db = (bl.min_y - bh.min_y)
                .abs()
                .max((bl.max_y - bh.max_y).abs())
                .max((bl.min_x - bh.min_x).abs())
                .max((bl.max_x - bh.max_x).abs());
            if db > self.max_bbox_diff {
                self.max_bbox_diff = db;
            }
            if bl.has_st && bh.has_st {
                for ch in 0..2 {
                    let ds = (bl.min_st[ch] - bh.min_st[ch])
                        .abs()
                        .max((bl.max_st[ch] - bh.max_st[ch]).abs());
                    if ds > self.max_st_diff {
                        self.max_st_diff = ds;
                    }
                }
            }
            if bl.has_z && bh.has_z {
                let dz = (bl.min_z - bh.min_z).abs().max((bl.max_z - bh.max_z).abs());
                if dz > self.max_z_diff {
                    self.max_z_diff = dz;
                }
            }
        }
        if self.max_rgb_diff.max(self.max_a_diff) > prev_worst {
            self.worst_shade_task = task_idx;
            self.worst_shade_kind = Some(kind);
        }
    }

    /// Compares one audio task's HLE shadow RDRAM writes against actual LLE RDRAM contents.
    pub fn record_audio_task(
        &mut self,
        writes: &[(u32, Vec<u8>)],
        mut read_rdram: impl FnMut(u32, &mut [u8]),
    ) {
        self.audio_tasks += 1;
        // Coalesce chronological shadow writes into final dirty intervals (last write wins per byte)
        // so reverb ring buffers / scratch regions written multiple times in one task are compared
        // against LLE's final RDRAM contents rather than stale intermediate writes.
        let mut ranges: Vec<(u32, u32)> = writes
            .iter()
            // Sound is written in at least 128 bytes. What is smaller are states, also where many lie side by side.
            .filter(|(_, b)| b.len() >= 128)
            .map(|(a, b)| {
                let s = *a & 0x00FF_FFFF;
                (s, s.saturating_add(b.len() as u32))
            })
            .collect();
        ranges.sort_unstable();
        let mut merged: Vec<(u32, u32)> = Vec::with_capacity(ranges.len());
        for (s, e) in ranges {
            if let Some(last) = merged.last_mut()
                && s <= last.1
            {
                last.1 = last.1.max(e);
            } else {
                merged.push((s, e));
            }
        }

        let mut task_samples = 0u64;
        let mut task_max = 0i32;
        let mut task_sq = 0.0f64;
        let mut hle_buf = Vec::new();
        let mut lle_buf = Vec::new();
        for (r_start, r_end) in merged {
            let len = (r_end - r_start) as usize;
            if (len & 1) != 0 {
                continue;
            }
            hle_buf.resize(len, 0);
            lle_buf.resize(len, 0);
            read_rdram(r_start, &mut lle_buf);
            // Replay shadow writes onto this interval in order (last write wins per byte).
            hle_buf.copy_from_slice(&lle_buf);
            for (w_addr, w_bytes) in writes {
                let ws = *w_addr & 0x00FF_FFFF;
                let we = ws.saturating_add(w_bytes.len() as u32);
                let lo = r_start.max(ws);
                let hi = r_end.min(we);
                if lo < hi {
                    let n = (hi - lo) as usize;
                    let d = (lo - r_start) as usize;
                    let s = (lo - ws) as usize;
                    hle_buf[d..d + n].copy_from_slice(&w_bytes[s..s + n]);
                }
            }
            for (h, l) in hle_buf.as_chunks::<2>().0.iter().zip(lle_buf.as_chunks::<2>().0.iter()) {
                let hs = i32::from(i16::from_be_bytes(*h));
                let ls = i32::from(i16::from_be_bytes(*l));
                let d = (hs - ls).abs();
                task_max = task_max.max(d);
                let df = f64::from(d);
                task_sq += df * df;
                task_samples += 1;
            }
        }
        self.audio_samples += task_samples;
        self.audio_max_diff = self.audio_max_diff.max(task_max);
        self.audio_sq_err += task_sq;
        if task_samples > 0 {
            let rms = (task_sq / (task_samples as f64)).sqrt();
            if rms > 500.0 || task_max > 4000 {
                self.audio_bad_tasks += 1;
            }
        }
    }

    /// Formats a machine-readable developer report of graphics and audio comparison results.
    #[must_use]
    pub fn report(&self) -> String {
        let mut out = format!(
            "rsp_hle_compare_gfx tasks {} aligned {} fallback {} state_diff_tasks {} state_diffs {} tri_lle {} tri_hle {} tri_batch_diffs {} tri_op_diffs {} max_rgb_diff {:.1} max_raw_rgb_diff {:.1} max_a_diff {:.1} max_bbox_diff {:.1} max_st_diff {:.1} max_z_diff {:.1} worst_task {} worst_kind {:?}\n",
            self.gfx_tasks,
            self.gfx_aligned_tasks,
            self.gfx_fallback_tasks,
            self.state_diff_tasks,
            self.state_diffs,
            self.tri_lle,
            self.tri_hle,
            self.tri_batch_count_diffs,
            self.tri_op_diffs,
            self.max_rgb_diff,
            self.max_raw_rgb_diff,
            self.max_a_diff,
            self.max_bbox_diff,
            self.max_st_diff,
            self.max_z_diff,
            self.worst_shade_task,
            self.worst_shade_kind,
        );
        if let Some((task, lo, ho, lw0, hw0, lw1, hw1)) = self.first_state_diff {
            out.push_str(&format!(
                "rsp_hle_compare_first_state_diff task {task} lle_op {lo:02x} hle_op {ho:02x} lle_w0 {lw0:016x} hle_w0 {hw0:016x} lle_w1 {lw1:016x} hle_w1 {hw1:016x}\n"
            ));
        }
        let rms = if self.audio_samples > 0 {
            (self.audio_sq_err / (self.audio_samples as f64)).sqrt()
        } else {
            0.0
        };
        out.push_str(&format!(
            "rsp_hle_compare_audio tasks {} fallback {} samples {} max_diff {} rms {:.1} bad_tasks {}\n",
            self.audio_tasks,
            self.audio_fallback_tasks,
            self.audio_samples,
            self.audio_max_diff,
            rms,
            self.audio_bad_tasks,
        ));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shaded_tri(rgba: [u8; 4]) -> Vec<u64> {
        let mut w = vec![0u64; 12];
        // op=0x0C (shaded triangle), yl=200 (800), ym=150 (600), yh=100 (400).
        w[0] = (0x0Cu64 << 56) | (800u64 << 32) | (600u64 << 16) | 400u64;
        w[2] = 100u64 << 48; // xh = 100.0
        w[4] = (u64::from(rgba[0]) << 48)
            | (u64::from(rgba[1]) << 32)
            | (u64::from(rgba[2]) << 16)
            | u64::from(rgba[3]);
        w
    }

    #[test]
    fn compare_detects_fog_alpha_mismatch_and_zero_diffs_when_matching() {
        let mut stats = CompareStats::default();
        let state = 0xFD10_0000_001C_6000u64;
        let lle_tri = shaded_tri([255, 255, 255, 0]);
        let hle_bad = shaded_tri([255, 255, 255, 255]);

        let mut lle_w = vec![state];
        lle_w.extend_from_slice(&lle_tri);
        let lens = vec![1u8, 12u8];

        // Identical task -> zero diffs.
        stats.record_gfx_task(UcodeKind::GfxFast3D, &lle_w, &lens, &lle_w, &lens);
        assert_eq!(stats.state_diffs, 0);
        assert_eq!(stats.max_a_diff, 0.0);
        assert_eq!(stats.max_rgb_diff, 0.0);

        // Alpha mismatch (0 vs 255) -> caught immediately.
        let mut hle_w = vec![state];
        hle_w.extend_from_slice(&hle_bad);
        stats.record_gfx_task(UcodeKind::GfxFast3D, &lle_w, &lens, &hle_w, &lens);
        assert_eq!(stats.gfx_aligned_tasks, 2);
        assert!((stats.max_a_diff - 255.0).abs() < 0.1);
        assert_eq!(stats.worst_shade_task, 1);
    }

    #[test]
    fn compare_audio_measures_pcm_rms_and_flags_bad_tasks() {
        let mut stats = CompareStats::default();
        let hle_bytes: Vec<u8> = (0..128i16).flat_map(|s| (s * 100).to_be_bytes()).collect();
        let lle_bytes: Vec<u8> = (0..128i16).flat_map(|s| (s * 100 + 1000).to_be_bytes()).collect();
        stats.record_audio_task(&[(0x1000, hle_bytes)], |_addr, dst| {
            dst.copy_from_slice(&lle_bytes);
        });
        assert_eq!(stats.audio_tasks, 1);
        assert_eq!(stats.audio_samples, 128);
        assert_eq!(stats.audio_max_diff, 1000);
        assert_eq!(stats.audio_bad_tasks, 1);
    }

    #[test]
    fn compare_audio_leaves_out_states_that_lie_side_by_side() {
        let mut stats = CompareStats::default();
        let states: Vec<_> = (0..8).map(|i| (0x1000 + i * 32, vec![1u8; 32])).collect();
        stats.record_audio_task(&states, |_, to| to.fill(0));
        assert_eq!((stats.audio_samples, stats.audio_max_diff), (0, 0));
    }

    #[test]
    fn compare_audio_coalesces_overlapping_writes_last_write_wins() {
        let mut stats = CompareStats::default();
        let stale: Vec<u8> = vec![0u8; 256];
        let final_pcm: Vec<u8> = (0..128i16).flat_map(|s| (s * 50).to_be_bytes()).collect();
        // Intermediate zero write followed by final write matching LLE -> 0 diff!
        stats.record_audio_task(&[(0x1000, stale), (0x1000, final_pcm.clone())], |_addr, dst| {
            dst.copy_from_slice(&final_pcm);
        });
        assert_eq!(stats.audio_samples, 128);
        assert_eq!(stats.audio_max_diff, 0);
        assert_eq!(stats.audio_bad_tasks, 0);
    }

    #[test]
    fn compare_gfx_truncates_post_full_sync_cpu_rdp_commands() {
        let mut stats = CompareStats::default();
        let set_cimg = 0xFF10_013F_0010_0000u64;
        let full_sync = 0xE900_0000_0000_0000u64;
        let cpu_clear = 0xF700_0000_0000_0000u64;
        let hle_w = vec![set_cimg, full_sync];
        let hle_l = vec![1u8, 1u8];
        let lle_w = vec![set_cimg, full_sync, cpu_clear];
        let lle_l = vec![1u8, 1u8, 1u8];
        stats.record_gfx_task(UcodeKind::GfxFast3D, &lle_w, &lle_l, &hle_w, &hle_l);
        assert_eq!(stats.state_diffs, 0);
        assert_eq!(stats.gfx_aligned_tasks, 1);
    }
}
