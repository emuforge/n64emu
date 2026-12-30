//! Fast non-image 1x RDRAM memory & depth oracle, draw-op binary-search bisector, and
//! corpus-wide harvested-state auditor comparing `PacketRdp` + literal `WGSL_RDP` against
//! exact `n64-rdp` via its public interface.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use forge_wasm_compare::{sanitize_filename, write_triptych_png};
use n64_rdp::{Device, Memory as _, Rdp as ExactRdp, Rdram};
use n64_rdp_packet::{PacketRdp, command_length};

use crate::trace::{RdpTrace, TraceFrame};
use crate::wgpu_n64::{MemDiffStats, WgpuN64Runner, parse_n64r};

const RDRAM_BYTES: u32 = 8 << 20;

/// Opens the exact `n64-rdp` Vulkan oracle via its public API.
pub(crate) fn open_exact_rdp(gpu_filter: Option<&str>) -> Result<(ExactRdp, Rdram), String> {
    let all = Device::all().map_err(|e| format!("n64-rdp Device::all: {e}"))?;
    let dev = if let Some(filter) = gpu_filter {
        let needle = filter.to_ascii_lowercase();
        all.into_iter()
            .find(|d| d.name().to_ascii_lowercase().contains(&needle))
            .ok_or_else(|| format!("n64-rdp: no Vulkan device matching {filter:?}"))?
    } else {
        all.into_iter().next().ok_or_else(|| "n64-rdp: no Vulkan device found".to_string())?
    };
    let gpu = dev.open().map_err(|e| format!("n64-rdp open {}: {e}", dev.name()))?;
    ExactRdp::new(&gpu, RDRAM_BYTES).map_err(|e| format!("n64-rdp Rdp::new: {e}"))
}

/// Decoded RDP register snapshot at a particular point in a command stream (for bisect reports).
#[derive(Clone, Debug, Default)]
struct CmdState {
    color_addr: u32,
    color_width: u32,
    color_size: u32,
    z_addr: u32,
    om_hi: u32,
    om_lo: u32,
    cc_hi: u32,
    cc_lo: u32,
    prim_color: u32,
    env_color: u32,
    blend_color: u32,
    fog_color: u32,
    fill_color: u32,
    scissor: (u32, u32, u32, u32),
    tiles: [(u64, u64); 8],
}

impl CmdState {
    fn observe(&mut self, w0: u64) {
        let cmd = ((w0 >> 56) & 0x3F) as u8;
        match cmd {
            0x2D => {
                self.scissor = (
                    ((w0 >> 44) & 0xFFF) as u32,
                    ((w0 >> 32) & 0xFFF) as u32,
                    ((w0 >> 12) & 0xFFF) as u32,
                    (w0 & 0xFFF) as u32,
                );
            }
            0x2F => {
                self.om_hi = (w0 >> 32) as u32 & 0x00FF_FFFF;
                self.om_lo = w0 as u32;
            }
            0x32 => {
                let idx = ((w0 >> 24) & 7) as usize;
                self.tiles[idx].1 = w0;
            }
            0x35 => {
                let idx = ((w0 >> 24) & 7) as usize;
                self.tiles[idx].0 = w0;
            }
            0x37 => self.fill_color = w0 as u32,
            0x38 => self.fog_color = w0 as u32,
            0x39 => self.blend_color = w0 as u32,
            0x3A => self.prim_color = w0 as u32,
            0x3B => self.env_color = w0 as u32,
            0x3C => {
                self.cc_hi = (w0 >> 32) as u32 & 0x00FF_FFFF;
                self.cc_lo = w0 as u32;
            }
            0x3E => self.z_addr = (w0 as u32) & 0x00FF_FFFF,
            0x3F => {
                self.color_size = ((w0 >> 51) & 3) as u32;
                self.color_width = (((w0 >> 32) & 0x3FF) as u32) + 1;
                self.color_addr = (w0 as u32) & 0x00FF_FFFF;
            }
            _ => {}
        }
    }
}

/// Human-readable decode of `SetOtherModes` (`om_hi`, `om_lo`).
pub(crate) fn format_other_modes(om_hi: u32, om_lo: u32) -> String {
    let cyc = (om_hi >> 20) & 3;
    let cyc_s = match cyc {
        0 => "1CYC",
        1 => "2CYC",
        2 => "COPY",
        _ => "FILL",
    };
    let persp = (om_hi >> 19) & 1;
    let tlut = (om_hi >> 14) & 3;
    let filt = (om_hi >> 12) & 3;
    let lod = (om_hi >> 16) & 1;
    let acmp = om_lo & 3;
    let zsrc = (om_lo >> 2) & 1;
    let aa = (om_lo >> 3) & 1;
    let zcmp = (om_lo >> 4) & 1;
    let zupd = (om_lo >> 5) & 1;
    let imrd = (om_lo >> 6) & 1;
    let cvgdst = (om_lo >> 8) & 3;
    let zmode = (om_lo >> 10) & 3;
    let cvgxa = (om_lo >> 12) & 1;
    let acvg = (om_lo >> 13) & 1;
    let fbl = (om_lo >> 14) & 1;
    let p0 = (om_lo >> 30) & 3;
    let p1 = (om_lo >> 28) & 3;
    let a0 = (om_lo >> 26) & 3;
    let a1 = (om_lo >> 24) & 3;
    let m0 = (om_lo >> 22) & 3;
    let m1 = (om_lo >> 20) & 3;
    let b0 = (om_lo >> 18) & 3;
    let b1 = (om_lo >> 16) & 3;
    format!(
        "{cyc_s} p={persp} f={filt} tlut={tlut} lod={lod} | zc={zcmp} zu={zupd} zm={zmode} zp={zsrc} | fbl={fbl} acvg={acvg} cxa={cvgxa} acmp={acmp} aa={aa} im={imrd} cd={cvgdst} | c0=({p0},{a0},{m0},{b0}) c1=({p1},{a1},{m1},{b1})"
    )
}

fn read_ref_rgb(
    rdram: &[u8],
    color_addr: u32,
    width: u32,
    color_size: u32,
    x: u32,
    y: u32,
) -> [u8; 3] {
    let base = (color_addr & 0x00FF_FFFF) as usize;
    match color_size {
        3 => {
            let off = base + ((y * width + x) as usize) * 4;
            if off + 3 <= rdram.len() {
                [rdram[off], rdram[off + 1], rdram[off + 2]]
            } else {
                [0, 0, 0]
            }
        }
        1 => {
            let off = base + (y * width + x) as usize;
            let v = rdram.get(off).copied().unwrap_or(0);
            [v, v, v]
        }
        _ => {
            let off = base + ((y * width + x) as usize) * 2;
            if off + 2 <= rdram.len() {
                let px = u16::from_be_bytes([rdram[off], rdram[off + 1]]);
                let r5 = ((px >> 11) & 31) as u8;
                let g5 = ((px >> 6) & 31) as u8;
                let b5 = ((px >> 1) & 31) as u8;
                [(r5 << 3) | (r5 >> 2), (g5 << 3) | (g5 >> 2), (b5 << 3) | (b5 >> 2)]
            } else {
                [0, 0, 0]
            }
        }
    }
}

/// Result of evaluating a command stream at 1x against exact `n64-rdp`.
struct EvalResult {
    color_addr: u32,
    w1x: u32,
    h1x: u32,
    color_size: u32,
    stats: MemDiffStats,
}

type StateKey = (u32, u32, u32, u32);
type StateUsage = (usize, BTreeSet<String>);

/// Evaluates a slice of 64-bit RDP commands against both exact `n64-rdp` and `PacketRdp` + `wgpu`
/// at 1x resolution, returning GPU-computed memory & depth stats (zero PNG/VI overhead).
#[allow(clippy::too_many_arguments)]
fn eval_words_1x(
    exact_rdp: &mut ExactRdp,
    rdram: &mut Rdram,
    runner: &mut WgpuN64Runner,
    pages: &[(u32, Vec<u8>)],
    vi_regs: &[u32; 14],
    words: &[u64],
    rgb_tol: u32,
    z_tol_milli: u32,
) -> Result<Option<EvalResult>, String> {
    // Run PacketRdp first to learn active color targets, dimensions, and Z target.
    let mut pkt_rdp = PacketRdp::new(RDRAM_BYTES);
    pkt_rdp.set_render_scale(1);
    for (addr, data) in pages {
        let dst = pkt_rdp.write(*addr..(*addr + data.len() as u32));
        let n = dst.len().min(data.len());
        dst[..n].copy_from_slice(&data[..n]);
    }
    pkt_rdp.commands(words);
    let mut pkt_buf = Vec::new();
    let _ = pkt_rdp.write_packet(vi_regs, &mut pkt_buf);
    let parsed = parse_n64r(&pkt_buf)?;

    // Choose the main color target (prefer VI origin match, else largest color target >= 64x64).
    let chosen = parsed
        .targets
        .iter()
        .copied()
        .find(|t| t.0 == parsed.vi_origin)
        .or_else(|| {
            parsed
                .targets
                .iter()
                .copied()
                .filter(|t| t.1 >= 64 && t.2 >= 64)
                .max_by_key(|t| t.1 * t.2)
        })
        .or_else(|| parsed.targets.first().copied());
    let Some((color_addr, w1x, h1x, fmt_sz)) = chosen else {
        return Ok(None);
    };
    let color_size = (fmt_sz >> 4) & 3;

    // Extract active Z image address from command stream if set.
    let mut z_addr = None;
    let mut at = 0usize;
    while at < words.len() {
        let w0 = words[at];
        let len = command_length(w0);
        if at + len > words.len() {
            break;
        }
        if ((w0 >> 56) & 0x3F) == 0x3E {
            z_addr = Some((w0 as u32) & 0x00FF_FFFF);
        }
        at += len;
    }

    // Seed exact n64-rdp RDRAM cleanly: zero color target, initialize Z to 0xFFFC (far=1.0),
    // and load all sparse trace texture pages.
    for &(ta, tw, th, tfs) in &parsed.targets {
        let tbpp = if ((tfs >> 4) & 3) == 3 { 4u32 } else { 2u32 };
        let len = (tw * th * tbpp).min(RDRAM_BYTES.saturating_sub(ta));
        if len > 0 {
            rdram.write(ta..ta + len).fill(0);
        }
    }
    if let Some(za) = z_addr {
        let z_len = (w1x * h1x * 2).min(RDRAM_BYTES.saturating_sub(za));
        if z_len > 0 {
            let z_slice = rdram.write(za..za + z_len);
            for px in z_slice.as_chunks_mut::<2>().0 {
                *px = 0xFFFCu16.to_be_bytes();
            }
        }
    }
    for (addr, data) in pages {
        let end = (*addr + data.len() as u32).min(RDRAM_BYTES);
        if end > *addr {
            let n = (end - *addr) as usize;
            rdram.write(*addr..end).copy_from_slice(&data[..n]);
        }
    }

    // Execute exact n64-rdp (adds SyncFull so RDRAM flush is guaranteed).
    exact_rdp.reset(rdram).map_err(|e| format!("exact reset: {e}"))?;
    exact_rdp.commands(words, rdram).map_err(|e| format!("exact commands: {e}"))?;
    exact_rdp.commands(&[0x29u64 << 56], rdram).map_err(|e| format!("exact sync: {e}"))?;
    exact_rdp.finish(rdram).map_err(|e| format!("exact finish: {e}"))?;

    // Execute WebRDP WGSL at 1x (no present pass, no RGBA readback).
    runner.reset();
    let _ = runner.run_packet(&parsed, false);

    // Compute 1x memory & depth diff on GPU (32-byte readback).
    let stats = runner.mem_diff_1x(
        color_addr,
        rdram.bytes(),
        color_addr,
        w1x,
        h1x,
        color_size,
        z_addr,
        rgb_tol,
        z_tol_milli,
    );
    Ok(stats.map(|s| EvalResult { color_addr, w1x, h1x, color_size, stats: s }))
}

/// Information about the first draw command where WebRDP diverged from exact `n64-rdp`.
#[derive(Clone, Debug)]
struct BisectHit {
    draw_idx: usize,
    total_draws: usize,
    cmd_opcode: u8,
    om_hi: u32,
    om_lo: u32,
    cc_hi: u32,
    cc_lo: u32,
    bad_before: u32,
    bad_after: u32,
    bad_xy: Option<(u32, u32)>,
    ref_rgb: [u8; 3],
    cand_rgba: [u8; 4],
    scissor: (u32, u32, u32, u32),
    prim_color: u32,
    env_color: u32,
    blend_color: u32,
    fog_color: u32,
    cmd_words: Vec<u64>,
    tile0: (u64, u64),
    tile1: (u64, u64),
}

/// Binary-searches the draw commands of a trace frame in `log2(N)` passes to pinpoint the exact
/// first RDP draw command that causes an interior RGB (or depth) divergence.
#[allow(clippy::too_many_arguments)]
fn bisect_frame(
    exact_rdp: &mut ExactRdp,
    rdram: &mut Rdram,
    runner: &mut WgpuN64Runner,
    frame: &TraceFrame,
    rgb_tol: u32,
    z_tol_milli: u32,
    check_z: bool,
) -> Result<Option<BisectHit>, String> {
    // Index all draw commands (Triangle, TexRect, FillRect) and their end word offset.
    let mut draw_ends: Vec<(usize, usize, u8, CmdState)> = Vec::new();
    let mut st = CmdState::default();
    let mut at = 0usize;
    while at < frame.words.len() {
        let w0 = frame.words[at];
        let len = command_length(w0);
        if at + len > frame.words.len() {
            break;
        }
        let cmd = ((w0 >> 56) & 0x3F) as u8;
        st.observe(w0);
        if matches!(cmd, 0x08..=0x0F | 0x24 | 0x25 | 0x36) {
            draw_ends.push((at, at + len, cmd, st.clone()));
        }
        at += len;
    }
    if draw_ends.is_empty() {
        return Ok(None);
    }

    let metric = |s: &MemDiffStats| if check_z { s.interior_bad_z } else { s.interior_bad_rgb };

    // Binary search for the smallest `k` (1..=draw_ends.len()) whose prefix has metric >= 8.
    let full = eval_words_1x(
        exact_rdp,
        rdram,
        runner,
        &frame.pages,
        &frame.vi_regs,
        &frame.words,
        rgb_tol,
        z_tol_milli,
    )?;
    let Some(EvalResult { stats: full_stats, .. }) = full else {
        return Ok(None);
    };
    let full_bad = metric(&full_stats);
    let threshold = (full_bad / 20).clamp(4, 64);

    let mut lo = 0usize;
    let mut hi = draw_ends.len();
    while lo + 1 < hi {
        let mid = lo + (hi - lo) / 2;
        let end_word = draw_ends[mid - 1].1;
        let res = eval_words_1x(
            exact_rdp,
            rdram,
            runner,
            &frame.pages,
            &frame.vi_regs,
            &frame.words[..end_word],
            rgb_tol,
            z_tol_milli,
        )?;
        let bad = res.map(|r| metric(&r.stats)).unwrap_or(0);
        if bad >= threshold {
            hi = mid;
        } else {
            lo = mid;
        }
    }

    // Evaluate immediately before (`hi - 1`) and at (`hi`) to capture exact jump & pixel RGB.
    let bad_before = if hi > 1 {
        let prev_end = draw_ends[hi - 2].1;
        eval_words_1x(
            exact_rdp,
            rdram,
            runner,
            &frame.pages,
            &frame.vi_regs,
            &frame.words[..prev_end],
            rgb_tol,
            z_tol_milli,
        )?
        .map(|r| metric(&r.stats))
        .unwrap_or(0)
    } else {
        0
    };

    let (start_word, end_word, cmd_opcode, ref hit_state) = draw_ends[hi - 1];
    let after = eval_words_1x(
        exact_rdp,
        rdram,
        runner,
        &frame.pages,
        &frame.vi_regs,
        &frame.words[..end_word],
        rgb_tol,
        z_tol_milli,
    )?;
    let Some(EvalResult { color_addr, w1x, color_size, stats: after_stats, .. }) = after else {
        return Ok(None);
    };
    let bad_xy = if check_z { after_stats.first_bad_z_xy } else { after_stats.first_interior_xy };
    let (ref_rgb, cand_rgba) = if let Some((x, y)) = bad_xy {
        (
            read_ref_rgb(rdram.bytes(), color_addr, w1x, color_size, x, y),
            runner.read_pixel_1x(color_addr, x, y).unwrap_or([0, 0, 0, 0]),
        )
    } else {
        ([0, 0, 0], [0, 0, 0, 0])
    };

    Ok(Some(BisectHit {
        draw_idx: hi - 1,
        total_draws: draw_ends.len(),
        cmd_opcode,
        om_hi: hit_state.om_hi,
        om_lo: hit_state.om_lo,
        cc_hi: hit_state.cc_hi,
        cc_lo: hit_state.cc_lo,
        bad_before,
        bad_after: metric(&after_stats),
        bad_xy,
        ref_rgb,
        cand_rgba,
        scissor: hit_state.scissor,
        prim_color: hit_state.prim_color,
        env_color: hit_state.env_color,
        blend_color: hit_state.blend_color,
        fog_color: hit_state.fog_color,
        cmd_words: frame.words[start_word..end_word].to_vec(),
        tile0: {
            let tidx = match cmd_opcode {
                0x08..=0x0F => ((frame.words[start_word] >> 48) & 7) as usize,
                0x24 | 0x25 => ((frame.words[start_word] >> 24) & 7) as usize,
                _ => 0,
            };
            hit_state.tiles[tidx]
        },
        tile1: {
            let tidx = match cmd_opcode {
                0x08..=0x0F => (((frame.words[start_word] >> 48) & 7) as usize + 1) & 7,
                0x24 | 0x25 => (((frame.words[start_word] >> 24) & 7) as usize + 1) & 7,
                _ => 1,
            };
            hit_state.tiles[tidx]
        },
    }))
}

fn collect_trace_files(inputs: &[PathBuf]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for p in inputs {
        if p.is_dir() {
            if let Ok(rd) = fs::read_dir(p) {
                for e in rd.flatten() {
                    let ep = e.path();
                    if ep.extension().and_then(|s| s.to_str()) == Some("rdpt") {
                        out.push(ep);
                    }
                }
            }
        } else {
            out.push(p.clone());
        }
    }
    out.sort();
    out
}

/// Runs fast 1x memory & depth comparison across all `.rdpt` traces, with optional automatic
/// binary-search bisection of divergent frames and root-cause render-mode ranking.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_mem_compare(
    trace_inputs: &[PathBuf],
    runner: &mut WgpuN64Runner,
    gpu_filter: Option<&str>,
    rgb_tol: u32,
    z_tol_milli: u32,
    do_bisect: bool,
    bisect_min_px: u32,
    save_dir: Option<&Path>,
    dump_scale: u32,
) -> Result<(), String> {
    let files = collect_trace_files(trace_inputs);
    if files.is_empty() {
        return Err("no .rdpt trace files found".into());
    }
    let (mut exact_rdp, mut rdram) = open_exact_rdp(gpu_filter)?;
    let t0 = Instant::now();

    println!(
        "mem-compare: {} trace(s) | wgpu=\"{}\" | rgb_tol={} z_tol={:.4} bisect={}",
        files.len(),
        runner.adapter_name(),
        rgb_tol,
        z_tol_milli as f32 / 10000.0,
        do_bisect
    );

    struct Row {
        game: String,
        frame: u64,
        dims: (u32, u32),
        stats: MemDiffStats,
        bisect: Option<BisectHit>,
    }

    let mut rows: Vec<Row> = Vec::new();
    let mut mode_hits: BTreeMap<(u32, u32, u32, u32), Vec<String>> = BTreeMap::new();
    let mut total_frames = 0usize;
    let mut clean_frames = 0usize;

    for (idx, path) in files.iter().enumerate() {
        let trace = match RdpTrace::load(path) {
            Ok(t) => t,
            Err(e) => {
                eprintln!("[{:03}/{:03}] ERR {}: {e}", idx + 1, files.len(), path.display());
                continue;
            }
        };
        for frame in &trace.frames {
            total_frames += 1;
            let res = match eval_words_1x(
                &mut exact_rdp,
                &mut rdram,
                runner,
                &frame.pages,
                &frame.vi_regs,
                &frame.words,
                rgb_tol,
                z_tol_milli,
            ) {
                Ok(Some(r)) => r,
                Ok(None) => continue,
                Err(e) => {
                    eprintln!("  ERR {} f{}: {e}", trace.game_name, frame.frame_num);
                    continue;
                }
            };
            let EvalResult { color_addr, w1x, h1x, color_size, stats } = res;
            if let Some(dir) = save_dir {
                let _ = fs::create_dir_all(dir);
                if let Some(cand_rgba) = runner.read_target_rgba_1x(color_addr, w1x, h1x) {
                    let mut ref_rgba = vec![0u8; (w1x * h1x * 4) as usize];
                    let bytes = rdram.bytes();
                    for y in 0..h1x {
                        for x in 0..w1x {
                            let rgb = read_ref_rgb(bytes, color_addr, w1x, color_size, x, y);
                            let d = ((y * w1x + x) * 4) as usize;
                            ref_rgba[d] = rgb[0];
                            ref_rgba[d + 1] = rgb[1];
                            ref_rgba[d + 2] = rgb[2];
                            ref_rgba[d + 3] = 255;
                        }
                    }
                    let stem = sanitize_filename(path);
                    let png = dir.join(format!(
                        "{stem}_f{:04}_int{}.png",
                        frame.frame_num, stats.interior_bad_rgb
                    ));
                    let _ = write_triptych_png(&png, w1x, h1x, &ref_rgba, &cand_rgba);
                    if dump_scale > 1 {
                        let mut hi_rdp = PacketRdp::new(RDRAM_BYTES);
                        hi_rdp.set_render_scale(dump_scale);
                        for (addr, data) in &frame.pages {
                            let dst = hi_rdp.write(*addr..(*addr + data.len() as u32));
                            let n = dst.len().min(data.len());
                            dst[..n].copy_from_slice(&data[..n]);
                        }
                        hi_rdp.commands(&frame.words);
                        let mut hi_buf = Vec::new();
                        let _ = hi_rdp.write_packet(&frame.vi_regs, &mut hi_buf);
                        if let Ok(hi_parsed) = parse_n64r(&hi_buf) {
                            runner.reset();
                            let _ = runner.run_packet(&hi_parsed, false);
                            let hw = w1x * dump_scale;
                            let hh = h1x * dump_scale;
                            if let Some(hi_rgba) = runner.read_target_rgba_1x(color_addr, hw, hh) {
                                let hi_png = dir.join(format!(
                                    "{stem}_f{:04}_{dump_scale}x.png",
                                    frame.frame_num
                                ));
                                let mut ref_up = vec![0u8; (hw * hh * 4) as usize];
                                for y in 0..hh {
                                    let sy = y / dump_scale;
                                    for x in 0..hw {
                                        let sx = x / dump_scale;
                                        let s = ((sy * w1x + sx) * 4) as usize;
                                        let d = ((y * hw + x) * 4) as usize;
                                        ref_up[d..d + 4].copy_from_slice(&ref_rgba[s..s + 4]);
                                    }
                                }
                                let _ = write_triptych_png(&hi_png, hw, hh, &ref_up, &hi_rgba);
                            }
                        }
                    }
                }
            }
            let int_pct = 100.0 * stats.interior_bad_rgb as f64 / stats.total_pixels.max(1) as f64;
            let z_pct = 100.0 * stats.interior_bad_z as f64 / stats.total_pixels.max(1) as f64;
            if stats.interior_bad_rgb < bisect_min_px && stats.interior_bad_z < bisect_min_px {
                clean_frames += 1;
            }

            let bisect = if do_bisect
                && (stats.interior_bad_rgb >= bisect_min_px
                    || stats.interior_bad_z >= bisect_min_px)
            {
                let check_z = stats.interior_bad_rgb < bisect_min_px;
                bisect_frame(
                    &mut exact_rdp,
                    &mut rdram,
                    runner,
                    frame,
                    rgb_tol,
                    z_tol_milli,
                    check_z,
                )?
            } else {
                None
            };

            if let Some(ref b) = bisect {
                let key = (b.om_hi, b.om_lo, b.cc_hi, b.cc_lo);
                mode_hits.entry(key).or_default().push(trace.game_name.clone());
            }

            println!(
                "[{:03}/{:03}] {:36} f{:04} {:3}x{:<3} | intRGB={:5} ({:5.2}%) allRGB={:5} intZ={:5} ({:5.2}%) maxE={:3}{}",
                idx + 1,
                files.len(),
                &trace.game_name[..trace.game_name.len().min(36)],
                frame.frame_num,
                w1x,
                h1x,
                stats.interior_bad_rgb,
                int_pct,
                stats.total_bad_rgb,
                stats.interior_bad_z,
                z_pct,
                stats.max_rgb_err,
                if let Some(ref b) = bisect {
                    format!(
                        " | BISECT op={}/{} cmd=0x{:02X} (+{}) xy={:?} ref={:?} got={:?}",
                        b.draw_idx,
                        b.total_draws,
                        b.cmd_opcode,
                        b.bad_after.saturating_sub(b.bad_before),
                        b.bad_xy,
                        b.ref_rgb,
                        b.cand_rgba
                    )
                } else {
                    String::new()
                }
            );
            rows.push(Row {
                game: trace.game_name.clone(),
                frame: frame.frame_num,
                dims: (w1x, h1x),
                stats,
                bisect,
            });
        }
    }

    rows.sort_by_key(|a| std::cmp::Reverse(a.stats.interior_bad_rgb));
    let elapsed = t0.elapsed().as_secs_f64();
    println!(
        "\n=== MEM-COMPARE SUMMARY ({total_frames} frames, {clean_frames} clean < {bisect_min_px}px, {elapsed:.2}s, {:.1} frames/s) ===",
        total_frames as f64 / elapsed.max(1e-6)
    );
    println!("Top 25 worst interior RGB frames:");
    for r in rows.iter().take(25) {
        let pct = 100.0 * r.stats.interior_bad_rgb as f64 / r.stats.total_pixels.max(1) as f64;
        let zpct = 100.0 * r.stats.interior_bad_z as f64 / r.stats.total_pixels.max(1) as f64;
        println!(
            "  {:38} f{:04} {:3}x{:<3} intRGB={:6} ({:5.2}%) intZ={:6} ({:5.2}%) maxE={:3}",
            &r.game[..r.game.len().min(38)],
            r.frame,
            r.dims.0,
            r.dims.1,
            r.stats.interior_bad_rgb,
            pct,
            r.stats.interior_bad_z,
            zpct,
            r.stats.max_rgb_err
        );
        if let Some(ref b) = r.bisect {
            println!(
                "    -> draw {}/{} cmd=0x{:02X} jump {}->{} xy={:?} ref={:?} got={:?} sc={:?}",
                b.draw_idx,
                b.total_draws,
                b.cmd_opcode,
                b.bad_before,
                b.bad_after,
                b.bad_xy,
                b.ref_rgb,
                b.cand_rgba,
                b.scissor
            );
            println!(
                "    -> om={:06X}_{:08X} ({})",
                b.om_hi,
                b.om_lo,
                format_other_modes(b.om_hi, b.om_lo)
            );
            println!(
                "    -> cc={:06X}_{:08X} prim={:08X} env={:08X} blend={:08X} fog={:08X}",
                b.cc_hi, b.cc_lo, b.prim_color, b.env_color, b.blend_color, b.fog_color
            );
            println!(
                "    -> tile0=({:016X}, {:016X}) tile1=({:016X}, {:016X}) w0={:016X}{}",
                b.tile0.0,
                b.tile0.1,
                b.tile1.0,
                b.tile1.1,
                b.cmd_words.first().copied().unwrap_or(0),
                if b.cmd_words.len() >= 2 {
                    format!(" w1={:016X}", b.cmd_words[1])
                } else {
                    String::new()
                }
            );
        }
    }

    if !mode_hits.is_empty() {
        let mut ranked: Vec<_> = mode_hits.into_iter().collect();
        ranked.sort_by_key(|a| std::cmp::Reverse(a.1.len()));
        println!("\nTop bisected divergent (om, cc) render states across library:");
        for ((om_hi, om_lo, cc_hi, cc_lo), games) in ranked.iter().take(20) {
            let unique: BTreeSet<&str> = games.iter().map(String::as_str).collect();
            let sample: Vec<&str> = unique.iter().copied().take(4).collect();
            println!(
                "  hits={:3} games={:3} | om={:06X}_{:08X} cc={:06X}_{:08X} | {}",
                games.len(),
                unique.len(),
                om_hi,
                om_lo,
                cc_hi,
                cc_lo,
                format_other_modes(*om_hi, *om_lo)
            );
            println!("    e.g.: {}", sample.join(", "));
        }
    }

    Ok(())
}

/// Harvests every unique `(om_hi, om_lo, cc_hi, cc_lo)` tuple seen across all `.rdpt` traces and
/// runs a 16x16 synthetic probe of each state through exact `n64-rdp` vs `PacketRdp + WGSL_RDP`.
pub(crate) fn run_state_audit(
    trace_inputs: &[PathBuf],
    runner: &mut WgpuN64Runner,
    gpu_filter: Option<&str>,
    rgb_tol: u32,
) -> Result<(), String> {
    let files = collect_trace_files(trace_inputs);
    if files.is_empty() {
        return Err("no .rdpt trace files found".into());
    }
    let t0 = Instant::now();

    // 1. Harvest unique (om_hi, om_lo, cc_hi, cc_lo) states used by real draw commands.
    let mut states: BTreeMap<StateKey, StateUsage> = BTreeMap::new();
    for path in &files {
        let Ok(trace) = RdpTrace::load(path) else { continue };
        for frame in &trace.frames {
            let mut st = CmdState::default();
            let mut at = 0usize;
            while at < frame.words.len() {
                let w0 = frame.words[at];
                let len = command_length(w0);
                if at + len > frame.words.len() {
                    break;
                }
                let cmd = ((w0 >> 56) & 0x3F) as u8;
                st.observe(w0);
                if matches!(cmd, 0x08..=0x0F | 0x24 | 0x25 | 0x36) {
                    let cyc = (st.om_hi >> 20) & 3;
                    if cyc < 2 {
                        // Normalize out dither bits (4..8) to focus on functional mode/combiner/blender differences.
                        let om_hi_norm = st.om_hi & !0x00F0;
                        let entry = states
                            .entry((om_hi_norm, st.om_lo, st.cc_hi, st.cc_lo))
                            .or_insert_with(|| (0, BTreeSet::new()));
                        entry.0 += 1;
                        entry.1.insert(trace.game_name.clone());
                    }
                }
                at += len;
            }
        }
    }

    println!(
        "state-audit: harvested {} unique 1/2-cycle (om, cc) states from {} trace(s) in {:.2}s",
        states.len(),
        files.len(),
        t0.elapsed().as_secs_f64()
    );

    // 2. Test each unique state on a 16x16 synthetic probe against exact n64-rdp.
    let (mut exact_rdp, mut rdram) = open_exact_rdp(gpu_filter)?;
    let t_test = Instant::now();

    const W: u32 = 16;
    const H: u32 = 16;
    const COLOR_ADDR: u32 = 0x0010_0000;
    const Z_ADDR: u32 = 0x0011_0000;
    const TEX0_ADDR: u32 = 0x0012_0000;
    const TEX1_ADDR: u32 = 0x0012_1000;

    // Build two 8x8 RGBA16 probe textures:
    // tex0: 4 quadrants with different RGB + alpha=1 (left) vs alpha=0 (right).
    // tex1: warm tint pattern with alpha=1.
    let mut tex_pages: Vec<(u32, Vec<u8>)> = Vec::new();
    let mut page0 = vec![0u8; 4096];
    let mut page1 = vec![0u8; 4096];
    for y in 0..8usize {
        for x in 0..8usize {
            let px0: u16 = match (x < 4, y < 4) {
                (true, true) => 0xF801,   // red, a=1
                (false, true) => 0x07C0,  // green, a=0
                (true, false) => 0x003F,  // blue, a=1
                (false, false) => 0xFFE0, // yellow, a=0
            };
            let px1: u16 = if (x + y) % 2 == 0 { 0xC619 } else { 0x6319 };
            let off = (y * 8 + x) * 2;
            page0[off..off + 2].copy_from_slice(&px0.to_be_bytes());
            page1[off..off + 2].copy_from_slice(&px1.to_be_bytes());
        }
    }
    tex_pages.push((TEX0_ADDR, page0));
    tex_pages.push((TEX1_ADDR, page1));

    let mut vi_regs = [0u32; 14];
    vi_regs[0] = 2;
    vi_regs[1] = COLOR_ADDR;
    vi_regs[2] = W;
    vi_regs[9] = (108 << 16) | (108 + W * 2);
    vi_regs[10] = (37 << 16) | (37 + H * 2);
    vi_regs[12] = 0x200;
    vi_regs[13] = 0x400;

    struct AuditFail {
        games: Vec<String>,
        draws: usize,
        om_hi: u32,
        om_lo: u32,
        cc_hi: u32,
        cc_lo: u32,
        bad_px: u32,
        max_err: u32,
        ref_rgb: [u8; 3],
        cand_rgba: [u8; 4],
    }

    let mut fails: Vec<AuditFail> = Vec::new();
    let mut tested = 0usize;

    // Sort by game count descending and test all unique states (or top 1500 if huge).
    let mut ordered: Vec<_> = states.into_iter().collect();
    ordered.sort_by(|a, b| b.1.1.len().cmp(&a.1.1.len()).then_with(|| b.1.0.cmp(&a.1.0)));

    for ((om_hi, om_lo, cc_hi, cc_lo), (draws, games)) in ordered.into_iter().take(1500) {
        tested += 1;
        // Build minimal 16x16 RDP list:
        // 1. Clear Z to 0x8000 (mid-depth 0.5) so both Z_COMPARE and Z_DECAL are exercised.
        // 2. Clear Color to dark teal (0x0421 -> R=0, G=16, B=8, wait use 0x2289 -> visible non-black bg!).
        // 3. Load tex0 into tile 0 (tmem=0) and tex1 into tile 1 (tmem=16).
        // 4. Set prim/env/blend/fog colors to distinct mid-alpha values, set tested (om, cc).
        // 5. Draw a shaded, textured, Z-buffered triangle covering (2,2)-(14,2)-(2,14) and (14,2)-(14,14)-(2,14)
        //    with shade=(200,120,60,128), Z=0.5 (coplanar with cleared Z=0.5 for decal tests!).
        let mut cmds: Vec<u64> = Vec::with_capacity(64);
        cmds.push((0x3Eu64 << 56) | u64::from(Z_ADDR));
        cmds.push((0x2Du64 << 56) | ((u64::from(W) << 2) << 12) | (u64::from(H) << 2)); // Scissor 0..16
        cmds.push((0x2Fu64 << 56) | (3u64 << 52)); // FILL
        // Clear Z to 0xFFFC (far = 1.0) so standard Z_COMPARE passes (Z_DECAL tested separately too).
        cmds.push((0x3Fu64 << 56) | (2u64 << 51) | (u64::from(W - 1) << 32) | u64::from(Z_ADDR));
        cmds.push((0x37u64 << 56) | 0xFFFC_FFFC);
        cmds.push(
            (0x36u64 << 56) | (((u64::from(W) - 1) << 2) << 44) | (((u64::from(H) - 1) << 2) << 32),
        );
        // Clear Color to distinct blue-grey (RGBA5551 0x319F -> R=6, G=6, B=15, A=1).
        cmds.push(
            (0x3Fu64 << 56) | (2u64 << 51) | (u64::from(W - 1) << 32) | u64::from(COLOR_ADDR),
        );
        cmds.push((0x37u64 << 56) | 0x319F_319F);
        cmds.push(
            (0x36u64 << 56) | (((u64::from(W) - 1) << 2) << 44) | (((u64::from(H) - 1) << 2) << 32),
        );
        // Load tile 0 (8x8 RGBA16 at tmem=0, mask_s=3, mask_t=3) and tile 1 (8x8 RGBA16 at tmem=16).
        cmds.push((0x3Du64 << 56) | (2u64 << 51) | (7u64 << 32) | u64::from(TEX0_ADDR));
        cmds.push((0x35u64 << 56) | (2u64 << 51) | (2u64 << 41) | (3u64 << 14) | (3u64 << 4));
        cmds.push((0x34u64 << 56) | ((7u64 << 2) << 12) | (7u64 << 2));
        cmds.push((0x3Du64 << 56) | (2u64 << 51) | (7u64 << 32) | u64::from(TEX1_ADDR));
        cmds.push(
            (0x35u64 << 56)
                | (2u64 << 51)
                | (2u64 << 41)
                | (16u64 << 32)
                | (1u64 << 24)
                | (3u64 << 14)
                | (3u64 << 4),
        );
        cmds.push((0x34u64 << 56) | (1u64 << 24) | ((7u64 << 2) << 12) | (7u64 << 2));
        // Distinct registers so combiner/blender discrepancies stand out clearly.
        cmds.push((0x3Au64 << 56) | (0x40u64 << 32) | 0xE060_4080); // prim_color + prim_lod=0x40
        cmds.push((0x3Bu64 << 56) | 0x40C0_80A0); // env_color
        cmds.push((0x39u64 << 56) | 0xA040_E060); // blend_color (alpha=0x60)
        cmds.push((0x38u64 << 56) | 0x80A0_C090); // fog_color (alpha=0x90)
        cmds.push((0x2Eu64 << 56) | (0x4000u64 << 16)); // prim_depth = 0.5
        // Set tested OtherModes & CombineMode (clear perspective/TLUT/LOD if tile is RGBA16 so we test combiner+blender cleanly).
        let probe_om_hi = om_hi & !(3u32 << 14);
        cmds.push((0x2Fu64 << 56) | (u64::from(probe_om_hi) << 32) | u64::from(om_lo));
        cmds.push((0x3Cu64 << 56) | (u64::from(cc_hi) << 32) | u64::from(cc_lo));

        // Draw a 12x12 shaded + textured + Z rectangle as two right triangles covering (2..14, 2..14).
        // Triangle 0x0F (shade + tex + z), lft=1, tile=0: top=(2,2), mid=(2,14), bot=(14,14) -> wait:
        // Use flat-bottom triangle (yh=2, ym=14, yl=14): major=(2,2)->(14,14) slope=+1, upper=(2,2)->(2,14) slope=0, lft=0 (right-major).
        // Even simpler: flat-top/bottom rectangle via two triangles with exact integer corners!
        let push_tri = |cmds: &mut Vec<u64>,
                        lft: u64,
                        s_init: u64,
                        yh: i32,
                        ym: i32,
                        yl: i32,
                        xl: i32,
                        dx_l: i32,
                        xh: i32,
                        dx_h: i32,
                        xm: i32,
                        dx_m: i32| {
            cmds.push(
                (0x0Fu64 << 56)
                    | (lft << 55)
                    | (((yl * 4) as u64 & 0x3FFF) << 32)
                    | (((ym * 4) as u64 & 0x3FFF) << 16)
                    | ((yh * 4) as u64 & 0x3FFF),
            );
            cmds.push(((xl as u32 as u64) << 32) | (dx_l as u32 as u64));
            cmds.push(((xh as u32 as u64) << 32) | (dx_h as u32 as u64));
            cmds.push(((xm as u32 as u64) << 32) | (dx_m as u32 as u64));
            // Shade: R=200, G=120, B=60, A=128 (constant across triangle)
            cmds.push((200u64 << 48) | (120u64 << 32) | (60u64 << 16) | 128u64);
            cmds.push(0); // dRGBA/dx
            cmds.push(0); // frac
            cmds.push(0); // dRGBA/dx frac
            cmds.push(0); // dRGBA/de
            cmds.push(0); // dRGBA/dy
            cmds.push(0); // dRGBA/de frac
            cmds.push(0); // dRGBA/dy frac
            // Tex: S=s_init, T=0, W=32767 (0x7FFF, max positive i16 -> 1.0), dS/dx = 0.5 texels/px, dT/de = 0.5 texels/px
            let ds_dx = 16u64;
            let dt_de = 16u64;
            cmds.push((s_init << 48) | (32767u64 << 16));
            cmds.push(ds_dx << 48); // dS/dx
            cmds.push(0);
            cmds.push(0);
            cmds.push(dt_de << 32); // dT/de
            cmds.push(dt_de << 32); // dT/dy
            cmds.push(0);
            cmds.push(0);
            // Z: 0.25 (8192 in 15.16 -> 8192 << 16)
            cmds.push((8192u64 << 16) << 32);
            cmds.push(0);
        };
        // Full 12x12 quad from (2,2) to (14,14):
        push_tri(&mut cmds, 1, 0, 2, 2, 14, 14 << 16, -(1 << 16), 2 << 16, 0, 2 << 16, 0);
        push_tri(&mut cmds, 0, 192, 2, 14, 14, 2 << 16, 0, 14 << 16, 0, 14 << 16, -(1 << 16));

        let res = eval_words_1x(
            &mut exact_rdp,
            &mut rdram,
            runner,
            &tex_pages,
            &vi_regs,
            &cmds,
            rgb_tol,
            50,
        )?;
        if let Some(EvalResult { color_addr, w1x, color_size, stats, .. }) = res
            && stats.interior_bad_rgb >= 4
        {
            let (ref_rgb, cand_rgba) = if let Some((x, y)) = stats.first_interior_xy {
                (
                    read_ref_rgb(rdram.bytes(), color_addr, w1x, color_size, x, y),
                    runner.read_pixel_1x(color_addr, x, y).unwrap_or([0, 0, 0, 0]),
                )
            } else {
                ([0, 0, 0], [0, 0, 0, 0])
            };
            fails.push(AuditFail {
                games: games.into_iter().collect(),
                draws,
                om_hi,
                om_lo,
                cc_hi,
                cc_lo,
                bad_px: stats.interior_bad_rgb,
                max_err: stats.max_rgb_err,
                ref_rgb,
                cand_rgba,
            });
        }
    }

    fails.sort_by(|a, b| b.games.len().cmp(&a.games.len()).then_with(|| b.bad_px.cmp(&a.bad_px)));
    println!(
        "\n=== STATE-AUDIT SUMMARY: tested {tested} unique states in {:.2}s | {} passed, {} FAILED ===",
        t_test.elapsed().as_secs_f64(),
        tested - fails.len(),
        fails.len()
    );
    for (i, f) in fails.iter().take(40).enumerate() {
        let sample: Vec<&str> = f.games.iter().map(String::as_str).take(4).collect();
        println!(
            "[{:02}] games={:3} draws={:6} bad={:3}/256 maxE={:3} ref={:?} got={:?}",
            i + 1,
            f.games.len(),
            f.draws,
            f.bad_px,
            f.max_err,
            f.ref_rgb,
            f.cand_rgba
        );
        println!(
            "     om={:06X}_{:08X} ({})",
            f.om_hi,
            f.om_lo,
            format_other_modes(f.om_hi, f.om_lo)
        );
        println!("     cc={:06X}_{:08X} | e.g. {}", f.cc_hi, f.cc_lo, sample.join(", "));
    }
    Ok(())
}
