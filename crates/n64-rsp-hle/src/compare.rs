//! **Per-task zero-drift RSP HLE vs LLE comparator (developer diagnostics).**
//!
//! Compares graphics RDP command streams and audio RDRAM PCM outputs produced by [`crate::RspHle`]
//! against the exact LLE RSP output for the same `OSTask` snapshot, with zero timing drift.

use crate::UcodeKind;

/// One triangle command, with the bits that the RDP does not use set to 0.
#[derive(Clone, PartialEq, Eq, Debug)]
struct Tri(Vec<u64>);

impl Tri {
    fn new(words: &[u64]) -> Self {
        let mut w = words.to_vec();
        let op = w[0] >> 56 & 7;
        let texture_at = if op & 4 == 0 { 4 } else { 12 };
        if op & 2 != 0 {
            // `s`, `t` and `w` fill three of the four parts of each word.
            w.iter_mut().skip(texture_at).take(8).for_each(|w| *w &= !0xFFFF);
        }
        Self(w)
    }

    fn op(&self) -> u8 {
        (self.0[0] >> 56 & 7) as u8
    }

    /// Bottom, middle and top in quarter lines, and the first X in 16.16.
    fn place(&self) -> [i32; 4] {
        let y = |shift: u32| (((self.0[0] >> shift & 0x3FFF) as i32) << 18) >> 18;
        [y(32), y(16), y(0), (self.0[2] >> 32) as i32]
    }

    /// First values of a group of four, in 16.16: of the colour, or of `s`, `t` and `w`.
    fn first(&self, at: usize) -> [f64; 4] {
        std::array::from_fn(|c| {
            let part = |w: u64| (w >> (48 - 16 * c)) as u16;
            f64::from((i32::from(part(self.0[at]) as i16) << 16) | i32::from(part(self.0[at + 2])))
                / 65536.0
        })
    }

    /// Largest difference of the first colours, of the texture place in texels, and of the depth.
    fn differences(&self, other: &Self) -> [f64; 3] {
        let largest =
            |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(a, b)| (a - b).abs()).fold(0.0, f64::max);
        let (mut d, mut at) = ([0.0; 3], 4);
        if self.op() & 4 != 0 {
            let level = |v: [f64; 4]| v.map(|c| c.clamp(0.0, 255.0));
            d[0] = largest(&level(self.first(at)), &level(other.first(at)));
            at += 8;
        }
        if self.op() & 2 != 0 {
            let texel = |[s, t, w, _]: [f64; 4]| {
                let scale = 1024.0 / w.max(1.0);
                [s * scale, t * scale]
            };
            d[1] = largest(&texel(self.first(at)), &texel(other.first(at)));
            at += 8;
        }
        if self.op() & 1 != 0 {
            let z = |t: &Self| f64::from((t.0[at] >> 32) as i32) / 65536.0;
            d[2] = (z(self) - z(other)).abs();
        }
        d
    }

    /// Whether both seem to come from the same corners.
    fn pairs_with(&self, other: &Self) -> bool {
        let (a, b) = (self.place(), other.place());
        self.op() == other.op()
            && (0..3).all(|i| a[i].abs_diff(b[i]) <= 2)
            && a[3].abs_diff(b[3]) < 1 << 17
    }
}

/// Parsed RDP command stream split into non-triangle state commands and the triangles between them.
struct ParsedStream {
    /// Non-triangle state commands `(op, word0, opt_word1)` excluding `NoOp` and `Sync*`.
    state: Vec<(u8, u64, u64)>,
    /// `batches[k]` holds the triangles before `state[k]` (`batches.len() == state.len() + 1`).
    batches: Vec<Vec<Tri>>,
    /// Number of `DP_FULL_SYNC` (`0x29`) commands seen.
    full_syncs: usize,
}

fn parse_stream(words: &[u64], lens: &[u8], stop_after_syncs: Option<usize>) -> ParsedStream {
    let mut state = Vec::new();
    let mut batches = vec![Vec::new()];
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
            if let Some(b) = batches.last_mut() {
                b.push(Tri::new(cmd));
            }
        } else if !matches!(op, 0x00 | 0x26 | 0x27 | 0x28) {
            // Skip NoOp and Sync* commands; normalize benign hardware-ignored bits:
            // - the two bits above the number of every command
            // - SetOtherMode (0x2F): bits 32..35, below the dither
            // - SetTimg/SetZimg/SetCimg (0x3D..=0x3F): bits 24..31 of RDRAM address (RDP is 24-bit)
            // - LoadTlut, SetTileSize, LoadBlock, LoadTile and SetTile: bits 27..31, above the tile
            let mut w0 = cmd[0] & !(0xC0 << 56);
            if op == 0x2F {
                w0 &= !0x0000_000F_0000_0000;
            } else if (0x3D..=0x3F).contains(&op) {
                w0 &= !0x0000_0000_FF00_0000;
            } else if matches!(op, 0x30 | 0x32..=0x35) {
                w0 &= !0x0000_0000_F800_0000;
            }
            let w1 = if cmd.len() > 1 { cmd[1] } else { 0 };
            state.push((op, w0, w1));
            batches.push(Vec::new());
        }
    }
    ParsedStream { state, batches, full_syncs }
}

/// How the triangles of some tasks compare.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TriCounts {
    /// Triangles that LLE drew.
    pub lle: u64,
    /// Triangles that HLE drew.
    pub hle: u64,
    /// Triangles with the same bits in both.
    pub same: u64,
    /// Pairs at the same place, with values that a picture hardly shows: at most 2 colour levels,
    /// a quarter of a texel and 8 depth units apart.
    pub close: u64,
    /// Pairs at the same place that differ by more.
    pub off: u64,
}

impl TriCounts {
    fn add(&mut self, o: Self) {
        self.lle += o.lle;
        self.hle += o.hle;
        self.same += o.same;
        self.close += o.close;
        self.off += o.off;
    }

    /// Triangles that one side drew alone, and pairs that differ visibly.
    #[must_use]
    pub fn wrong(&self) -> u64 {
        let paired = self.same + self.close + self.off;
        self.lle + self.hle - 2 * paired + self.off
    }

    /// Pairs the triangles of a batch in their order.
    fn count(&mut self, lle: &[Tri], hle: &[Tri]) {
        /// How far a partner may lie ahead.
        const AHEAD: usize = 16;
        self.lle += lle.len() as u64;
        self.hle += hle.len() as u64;
        let mut rest = hle;
        for l in lle {
            let near = &rest[..rest.len().min(AHEAD)];
            let Some(at) = near
                .iter()
                .position(|h| h == l)
                .or_else(|| near.iter().position(|h| h.pairs_with(l)))
            else {
                continue;
            };
            let [colour, texel, depth] = l.differences(&rest[at]);
            if rest[at] == *l {
                self.same += 1;
            } else if colour <= 2.0 && texel <= 0.25 && depth <= 8.0 {
                self.close += 1;
            } else {
                self.off += 1;
            }
            rest = &rest[at + 1..];
        }
    }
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
    /// Triangles of all aligned tasks.
    pub tris: TriCounts,
    /// Triangles by microcode.
    pub tris_by_kind: Vec<(UcodeKind, TriCounts)>,
    /// The tasks with the most triangles that are wrong, worst first.
    pub worst_tasks: Vec<(u64, UcodeKind, TriCounts)>,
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

        let mut tris = TriCounts::default();
        for (l, h) in lle.batches.iter().zip(&hle.batches) {
            tris.count(l, h);
        }
        self.tris.add(tris);
        match self.tris_by_kind.iter_mut().find(|(k, _)| *k == kind) {
            Some((_, sum)) => sum.add(tris),
            None => self.tris_by_kind.push((kind, tris)),
        }
        if tris.wrong() > 0 {
            self.worst_tasks.push((task_idx, kind, tris));
            self.worst_tasks.sort_by_key(|(_, _, t)| std::cmp::Reverse(t.wrong()));
            self.worst_tasks.truncate(4);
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
            "rsp_hle_compare_gfx tasks {} aligned {} fallback {} state_diff_tasks {} state_diffs {}\n",
            self.gfx_tasks,
            self.gfx_aligned_tasks,
            self.gfx_fallback_tasks,
            self.state_diff_tasks,
            self.state_diffs,
        );
        let tris = |t: &TriCounts| {
            format!(
                "lle {} hle {} same {} close {} off {} wrong {}",
                t.lle,
                t.hle,
                t.same,
                t.close,
                t.off,
                t.wrong()
            )
        };
        out.push_str(&format!("rsp_hle_compare_tris all {}\n", tris(&self.tris)));
        for (kind, t) in &self.tris_by_kind {
            out.push_str(&format!("rsp_hle_compare_tris {kind:?} {}\n", tris(t)));
        }
        for (task, kind, t) in &self.worst_tasks {
            out.push_str(&format!("rsp_hle_compare_worst task {task} {kind:?} {}\n", tris(t)));
        }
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
        assert_eq!(stats.tris, TriCounts { lle: 1, hle: 1, same: 1, ..TriCounts::default() });

        // Alpha mismatch (0 vs 255) -> caught immediately.
        let mut hle_w = vec![state];
        hle_w.extend_from_slice(&hle_bad);
        stats.record_gfx_task(UcodeKind::GfxFast3D, &lle_w, &lens, &hle_w, &lens);
        assert_eq!(stats.gfx_aligned_tasks, 2);
        assert_eq!((stats.tris.same, stats.tris.off), (1, 1));
        assert_eq!(stats.worst_tasks[0].0, 1);

        // One level is close enough, and a triangle that is missing is wrong.
        let near = shaded_tri([255, 254, 255, 0]);
        let mut hle_w = vec![state];
        hle_w.extend_from_slice(&near);
        stats.record_gfx_task(UcodeKind::GfxFast3D, &lle_w, &lens, &hle_w, &lens);
        assert_eq!((stats.tris.close, stats.tris.wrong()), (1, 1));
        stats.record_gfx_task(UcodeKind::GfxFast3D, &lle_w, &lens, &[state], &lens[..1]);
        assert_eq!(stats.tris.wrong(), 2);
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

    #[test]
    fn bits_that_the_rdp_does_not_use_are_no_difference() {
        let mut stats = CompareStats::default();
        let lle = [0xF510_5400_2700_0000u64, 0xE47F_F00F_0000_0000, 0];
        let hle = [0x3510_5400_0700_0000u64, 0x247F_F00F_0000_0000, 0];
        stats.record_gfx_task(UcodeKind::GfxFast3D, &lle, &[1, 2], &hle, &[1, 2]);
        assert_eq!(stats.state_diffs, 0);
        let other_tile = [0x3510_5400_0600_0000u64, hle[1], 0];
        stats.record_gfx_task(UcodeKind::GfxFast3D, &lle, &[1, 2], &other_tile, &[1, 2]);
        assert_eq!(stats.state_diffs, 1);
    }

    #[test]
    fn another_dither_is_a_difference_and_the_bits_below_it_are_none() {
        let diffs = |hle: u64| {
            let mut stats = CompareStats::default();
            let lle = [0xEF08_0CFF_0000_0000u64];
            stats.record_gfx_task(UcodeKind::GfxFast3D, &lle, &[1], &[hle], &[1]);
            stats.state_diffs
        };
        assert_eq!(diffs(0xEF08_0CF0_0000_0000), 0);
        assert_eq!(diffs(0xEF08_0C3F_0000_0000), 1); // RGB
        assert_eq!(diffs(0xEF08_0CCF_0000_0000), 1); // alpha
    }
}
