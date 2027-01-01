//! Multi-threaded headless broken-title sweep for the WebAssembly (`PacketConsole`: `fast_hle`
//! + `n64-rsp-hle` + `PacketRdp`) and desktop HLE (`FastmemJit` + `n64-rsp-hle`) paths.
//!
//! Runs every discovered retail ROM in parallel on CPU threads (zero Vulkan overhead), detects
//! errors, black screens, splash-screen freezes, RDP stalls, and mode divergences, then
//! automatically cross-checks every broken title against `LLE CPU + RSP HLE`, `fast_hle + LLE RSP`,
//! and `Accurate` to pinpoint the exact guilty subsystem and bucket failures by signature.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use forge_wasm_compare::read_rom_or_zip;
use n64_rdp_packet::N64F_FORMAT;
use n64emu_core::{Options, PacketConsole, Pad};

use crate::trace::count_draw_cmds;
use crate::wgpu_n64::parse_n64r;

const N64_EXTS: &[&str] = &[".z64", ".v64", ".n64"];
const MAX_ROM_BYTES: u64 = 128 << 20;
const PER_RUN_TIMEOUT_SECS: u64 = 20;

/// Execution stack tested for a single ROM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StackMode {
    /// Exact `wasm32` stack: `fast_hle` + `n64-rsp-hle` + `PacketRdp` + 1-frame async `"N64F"` writeback.
    Wasm,
    /// `wasm32` stack without `"N64F"` GPU-to-RDRAM writeback (isolates writeback corruption).
    WasmNoWb,
    /// Desktop all-HLE stack: `FastmemJit` CPU dynarec + `n64-rsp-hle` + `PacketRdp`.
    DesktopHle,
    /// Accurate LLE VR4300 + `n64-rsp-hle` + `PacketRdp`.
    LleCpuRspHle,
    /// Portable `fast_hle` CPU interpreter + Accurate LLE RSP (with RSP JIT) + `PacketRdp`.
    FastHleLleRsp,
    /// Accurate LLE VR4300 + Accurate LLE RSP (with RSP JIT) + `PacketRdp`.
    Accurate,
}

impl StackMode {
    fn label(self) -> &'static str {
        match self {
            Self::Wasm => "wasm+N64F",
            Self::WasmNoWb => "wasm_no_wb",
            Self::DesktopHle => "desk_hle",
            Self::LleCpuRspHle => "lle_cpu+rsp_hle",
            Self::FastHleLleRsp => "fast_hle+lle_rsp",
            Self::Accurate => "accurate",
        }
    }
}

/// Telemetry collected from one headless run of a ROM under one [`StackMode`].
#[derive(Clone, Debug, Default)]
pub(crate) struct RunTelemetry {
    pub(crate) error: Option<String>,
    pub(crate) timed_out: bool,
    pub(crate) frames_run: u64,
    pub(crate) first_vi_frame: u64,
    pub(crate) first_draw_frame: u64,
    pub(crate) last_draw_frame: u64,
    pub(crate) active_draw_frames: u64,
    pub(crate) total_tris: u64,
    pub(crate) total_rects: u64,
    pub(crate) rdp_full_syncs: u64,
    pub(crate) sound_buffers: u64,
    pub(crate) vi_origin_changes: u64,
    pub(crate) last_vi_change_frame: u64,
    pub(crate) pc_end: u64,
    pub(crate) rsp_fallback: u64,
    pub(crate) rsp_unk_gfx: u64,
    pub(crate) ucodes: String,
    pub(crate) elapsed_s: f64,
}

impl RunTelemetry {
    fn is_healthy(&self, target_frames: u64) -> bool {
        if self.error.is_some() || self.timed_out {
            return false;
        }
        if self.first_vi_frame == 0 {
            return false;
        }
        // Consider active if either RDP draws or VI framebuffer swaps continued into the final 3s.
        let rdp_alive = self.rdp_full_syncs >= 8
            && self.active_draw_frames >= 5
            && self.last_draw_frame + 180 >= target_frames;
        let vi_alive =
            self.vi_origin_changes >= 8 && self.last_vi_change_frame + 180 >= target_frames;
        rdp_alive || vi_alive
    }

    fn status_tag(&self, target_frames: u64) -> &'static str {
        if self.error.is_some() {
            "ERROR"
        } else if self.timed_out {
            "TIMEOUT"
        } else if self.first_vi_frame == 0 {
            "NO_VIDEO"
        } else if self.active_draw_frames == 0 && self.vi_origin_changes < 4 {
            "NO_DRAWS"
        } else if self.last_draw_frame + 180 < target_frames
            && self.last_vi_change_frame + 180 < target_frames
        {
            "FREEZE"
        } else if self.rdp_full_syncs < 8 && self.vi_origin_changes < 8 {
            "LOW_SYNCS"
        } else {
            "OK"
        }
    }

    fn short(&self, target_frames: u64) -> String {
        let tag = self.status_tag(target_frames);
        if let Some(err) = &self.error {
            return format!("{tag}({err})");
        }
        format!(
            "{tag}(f={} sync={} draw={}..{} vi_chg={} snd={} fb={} unk={} pc=0x{:08X})",
            self.frames_run,
            self.rdp_full_syncs,
            self.first_draw_frame,
            self.last_draw_frame,
            self.vi_origin_changes,
            self.sound_buffers,
            self.rsp_fallback,
            self.rsp_unk_gfx,
            self.pc_end as u32
        )
    }
}

fn sweep_pads(frame: u64) -> [Pad; 4] {
    let mut pads = [Pad { buttons: 0, x: 0, y: 0 }; 4];
    let btn_a: u16 = 1 << 0;
    let btn_start: u16 = 1 << 3;
    if frame >= 300 && (frame - 300) % 180 < 5 {
        pads[0].buttons = btn_start;
    } else if frame >= 390 && (frame - 390) % 180 < 5 {
        pads[0].buttons = btn_a;
    }
    pads
}

fn parse_rsp_hle_report(report: &str) -> (u64, u64, String) {
    let mut fallback = 0u64;
    let mut unk_gfx = 0u64;
    let mut ucodes = Vec::new();
    for line in report.lines() {
        if let Some(rest) = line.strip_prefix("rsp_hle ") {
            let toks: Vec<&str> = rest.split_whitespace().collect();
            for pair in toks.as_chunks::<2>().0 {
                match pair[0] {
                    "fallback" => fallback = pair[1].parse().unwrap_or(0),
                    "unk_gfx" => unk_gfx = pair[1].parse().unwrap_or(0),
                    _ => {}
                }
            }
        } else if let Some(rest) = line.strip_prefix("rsp_hle_ucode ") {
            ucodes.push(rest.trim().to_string());
        }
    }
    (fallback, unk_gfx, ucodes.join(" | "))
}

/// Runs a single ROM in memory under `mode` for `frames` frames and returns its telemetry.
pub(crate) fn run_one_mode(rom: &[u8], frames: u64, mode: StackMode) -> RunTelemetry {
    let t0 = Instant::now();
    let mut tel = RunTelemetry::default();
    let opts = Options::default();
    let mut pc = match PacketConsole::new(rom, &opts) {
        Ok(c) => c,
        Err(e) => {
            tel.error = Some(format!("new: {e}"));
            tel.elapsed_s = t0.elapsed().as_secs_f64();
            return tel;
        }
    };
    match mode {
        StackMode::Wasm | StackMode::WasmNoWb => {}
        StackMode::DesktopHle => {
            if let Err(e) = pc.use_fastmem_jit() {
                tel.error = Some(format!("fastmem: {e}"));
                tel.elapsed_s = t0.elapsed().as_secs_f64();
                return tel;
            }
        }
        StackMode::LleCpuRspHle => {
            pc.use_accurate_cpu();
        }
        StackMode::FastHleLleRsp => {
            pc.set_rsp_hle(false);
        }
        StackMode::Accurate => {
            pc.use_accurate_cpu();
            pc.set_rsp_hle(false);
        }
    }
    pc.enable_rdp_tap();

    let mut pkt_scratch = Vec::new();
    let mut last_vi_origin = u32::MAX;
    let mut pending_wb: Option<(u32, u32, u32, u32)> = None;
    let mut wb_buf: Vec<u8> = Vec::new();
    let simulate_wb = mode == StackMode::Wasm;

    for frame in 1..=frames {
        if t0.elapsed().as_secs() >= PER_RUN_TIMEOUT_SECS {
            tel.timed_out = true;
            break;
        }
        // Deliver previous frame's simulated async `"N64F"` readback before running the next frame,
        // matching `WebGpuN64Renderer` / `WebGl2N64Renderer`'s 1-frame-delayed feedback channel.
        if simulate_wb && let Some((dram_addr, rw, rh, bpp)) = pending_wb.take() {
            let byte_len = 16 + (rw as usize) * (rh as usize) * (bpp as usize);
            wb_buf.resize(byte_len, 0);
            wb_buf[0..4].copy_from_slice(&dram_addr.to_le_bytes());
            wb_buf[4..8].copy_from_slice(&rw.to_le_bytes());
            wb_buf[8..12].copy_from_slice(&rh.to_le_bytes());
            wb_buf[12..16].copy_from_slice(&bpp.to_le_bytes());
            // Fill with non-zero pixel bytes (RGBA5551 / RGBA8888) so out-of-bounds or stale-target
            // writebacks trigger real crashes/freezes just like rendered browser frames.
            wb_buf[16..byte_len].fill(0x55);
            pc.apply_gpu_feedback(N64F_FORMAT, &wb_buf[..byte_len]);
        }
        let pads = sweep_pads(frame);
        if let Err(e) = pc.run_frame(pads, true) {
            tel.error = Some(format!("f{frame}: {e}"));
            break;
        }
        tel.frames_run = frame;
        let words = pc.take_rdp_tap();
        let _ = pc.write_gpu_packet(&mut pkt_scratch);

        if simulate_wb
            && let Ok(parsed) = parse_n64r(&pkt_scratch)
            && !parsed.vi_blank
            && !parsed.vi_from_rdram
        {
            let mut chosen = None;
            for &(dram_addr, w1x, h1x, fmt_sz) in &parsed.targets {
                if w1x >= 160 && h1x >= 120 {
                    let bpp = if ((fmt_sz >> 4) & 3) == 3 { 4u32 } else { 2u32 };
                    chosen = Some((dram_addr, w1x, h1x, bpp));
                }
            }
            if chosen.is_some() {
                pending_wb = chosen;
            }
        }

        let vi = pc.vi_registers();
        let vi_type = vi[0] & 3;
        let vi_origin = vi[1] & 0x00FF_FFFF;
        if vi_type >= 2 {
            if tel.first_vi_frame == 0 {
                tel.first_vi_frame = frame;
            }
            if vi_origin != last_vi_origin {
                if last_vi_origin != u32::MAX {
                    tel.vi_origin_changes += 1;
                    tel.last_vi_change_frame = frame;
                }
                last_vi_origin = vi_origin;
            }
        }
        let (tris, rects) = count_draw_cmds(&words);
        if tris + rects > 0 {
            if tel.first_draw_frame == 0 {
                tel.first_draw_frame = frame;
            }
            tel.last_draw_frame = frame;
            tel.active_draw_frames += 1;
            tel.total_tris += u64::from(tris);
            tel.total_rects += u64::from(rects);
        }
    }

    tel.pc_end = pc.processor_place();
    for c in pc.counters() {
        match c.name {
            "rdp_full_syncs" => tel.rdp_full_syncs = c.count,
            "sound_buffers" => tel.sound_buffers = c.count,
            _ => {}
        }
    }
    if let Some(rep) = pc.rsp_hle_report() {
        let (fb, unk, uc) = parse_rsp_hle_report(&rep);
        tel.rsp_fallback = fb;
        tel.rsp_unk_gfx = unk;
        tel.ucodes = uc;
    }
    tel.elapsed_s = t0.elapsed().as_secs_f64();
    tel
}

struct GameSweepRow {
    name: String,
    wasm: RunTelemetry,
    wasm_no_wb: Option<RunTelemetry>,
    desk: RunTelemetry,
    lle_cpu_rsp_hle: Option<RunTelemetry>,
    fast_hle_lle_rsp: Option<RunTelemetry>,
    accurate: Option<RunTelemetry>,
    bucket: String,
    reason: String,
}

fn is_flagged(wasm: &RunTelemetry, desk: &RunTelemetry, frames: u64) -> Option<String> {
    let mut reasons = Vec::new();
    if !wasm.is_healthy(frames) {
        reasons.push(format!("wasm={}", wasm.status_tag(frames)));
    }
    if !desk.is_healthy(frames) {
        reasons.push(format!("desk={}", desk.status_tag(frames)));
    }
    // Also catch cases where one mode runs significantly fewer syncs or stalls earlier than the other.
    if wasm.is_healthy(frames) && desk.is_healthy(frames) {
        if desk.rdp_full_syncs >= 30 && wasm.rdp_full_syncs * 2 < desk.rdp_full_syncs {
            reasons
                .push(format!("wasm_low_syncs({}<{})", wasm.rdp_full_syncs, desk.rdp_full_syncs));
        } else if wasm.rdp_full_syncs >= 30 && desk.rdp_full_syncs * 2 < wasm.rdp_full_syncs {
            reasons
                .push(format!("desk_low_syncs({}<{})", desk.rdp_full_syncs, wasm.rdp_full_syncs));
        }
        if desk.sound_buffers >= 20 && wasm.sound_buffers == 0 {
            reasons.push("wasm_silent".into());
        } else if wasm.sound_buffers >= 20 && desk.sound_buffers == 0 {
            reasons.push("desk_silent".into());
        }
    }
    if reasons.is_empty() { None } else { Some(reasons.join(", ")) }
}

fn classify_bucket(
    wasm: &RunTelemetry,
    wasm_no_wb: Option<&RunTelemetry>,
    desk: &RunTelemetry,
    lle_cpu_rsp_hle: Option<&RunTelemetry>,
    fast_hle_lle_rsp: Option<&RunTelemetry>,
    accurate: Option<&RunTelemetry>,
    frames: u64,
) -> String {
    let w_ok = wasm.is_healthy(frames);
    let wnw_ok = wasm_no_wb.is_some_and(|t| t.is_healthy(frames));
    let d_ok = desk.is_healthy(frames);
    let lr_ok = lle_cpu_rsp_hle.is_some_and(|t| t.is_healthy(frames));
    let fl_ok = fast_hle_lle_rsp.is_some_and(|t| t.is_healthy(frames));
    let acc_ok = accurate.is_some_and(|t| t.is_healthy(frames));

    if !w_ok && wnw_ok {
        return format!("N64F_WRITEBACK_ONLY/{}", wasm.status_tag(frames));
    }
    if !w_ok && d_ok {
        return format!("FAST_HLE_CPU_ONLY/{}", wasm.status_tag(frames));
    }
    if w_ok && !d_ok {
        return format!("FASTMEM_JIT_ONLY/{}", desk.status_tag(frames));
    }
    if !w_ok && !d_ok {
        if lr_ok {
            return format!("BOTH_CPU_HLE/{}", wasm.status_tag(frames));
        }
        if fl_ok || acc_ok {
            if !fl_ok && acc_ok {
                return format!("CPU_AND_RSP_HLE/{}", wasm.status_tag(frames));
            }
            return format!("RSP_HLE_ONLY/{}", wasm.status_tag(frames));
        }
        return format!("PACKET_OR_ACCURATE/{}", wasm.status_tag(frames));
    }
    "DIVERGENT_SYNC_OR_SOUND".into()
}

/// Runs the full-library broken-title sweep on the WASM (`fast_hle + rsp_hle + PacketRdp`) and
/// desktop HLE (`FastmemJit + rsp_hle + PacketRdp`) paths, cross-checking every flagged game
/// against LLE CPU / LLE RSP / Accurate and printing a bucketed triage report.
pub(crate) fn run_sweep_health(roms: &[PathBuf], frames: u64, threads: usize, out_dir: &Path) {
    let t0 = Instant::now();
    let total = roms.len();
    let workers = threads.max(1).min(total.max(1));
    let next_idx = AtomicUsize::new(0);
    let ok_both = AtomicUsize::new(0);
    let flagged_count = AtomicUsize::new(0);
    let results: Mutex<Vec<GameSweepRow>> = Mutex::new(Vec::new());
    let print_lock = Mutex::new(());

    println!("=== WASM & HLE BROKEN SWEEP: {total} ROM(s), frames={frames}, threads={workers} ===");

    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let i = next_idx.fetch_add(1, Ordering::Relaxed);
                    if i >= total {
                        break;
                    }
                    let rom_path = &roms[i];
                    let name =
                        rom_path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                    let rom = match read_rom_or_zip(rom_path, N64_EXTS, MAX_ROM_BYTES) {
                        Ok(b) => b,
                        Err(e) => {
                            let t = RunTelemetry { error: Some(e), ..Default::default() };
                            flagged_count.fetch_add(1, Ordering::Relaxed);
                            let mut g = results.lock().unwrap();
                            g.push(GameSweepRow {
                                name,
                                wasm: t.clone(),
                                wasm_no_wb: None,
                                desk: t,
                                lle_cpu_rsp_hle: None,
                                fast_hle_lle_rsp: None,
                                accurate: None,
                                bucket: "ROM_READ_ERROR".into(),
                                reason: "read_rom_or_zip failed".into(),
                            });
                            continue;
                        }
                    };

                    let wasm = run_one_mode(&rom, frames, StackMode::Wasm);
                    let desk = run_one_mode(&rom, frames, StackMode::DesktopHle);

                    if let Some(reason) = is_flagged(&wasm, &desk, frames) {
                        // Cross-check to isolate exact subsystem.
                        let wasm_no_wb = if !wasm.is_healthy(frames) {
                            Some(run_one_mode(&rom, frames, StackMode::WasmNoWb))
                        } else {
                            None
                        };
                        let wb_only = wasm_no_wb.as_ref().is_some_and(|t| t.is_healthy(frames));
                        let lle_cpu_rsp_hle =
                            if !wb_only && (!wasm.is_healthy(frames) || !desk.is_healthy(frames)) {
                                Some(run_one_mode(&rom, frames, StackMode::LleCpuRspHle))
                            } else {
                                None
                            };
                        let fast_hle_lle_rsp = if !wb_only && !wasm.is_healthy(frames) {
                            Some(run_one_mode(&rom, frames, StackMode::FastHleLleRsp))
                        } else {
                            None
                        };
                        let need_acc =
                            lle_cpu_rsp_hle.as_ref().is_some_and(|t| !t.is_healthy(frames));
                        let accurate = if need_acc {
                            Some(run_one_mode(&rom, frames, StackMode::Accurate))
                        } else {
                            None
                        };
                        let bucket = classify_bucket(
                            &wasm,
                            wasm_no_wb.as_ref(),
                            &desk,
                            lle_cpu_rsp_hle.as_ref(),
                            fast_hle_lle_rsp.as_ref(),
                            accurate.as_ref(),
                            frames,
                        );
                        flagged_count.fetch_add(1, Ordering::Relaxed);
                        {
                            let _p = print_lock.lock().unwrap();
                            println!(
                                "[{:03}/{:03}] FLAG {:36} | {:28} | wasm={} | desk={}",
                                i + 1,
                                total,
                                &name[..name.len().min(36)],
                                bucket,
                                wasm.short(frames),
                                desk.short(frames),
                            );
                        }
                        results.lock().unwrap().push(GameSweepRow {
                            name,
                            wasm,
                            wasm_no_wb,
                            desk,
                            lle_cpu_rsp_hle,
                            fast_hle_lle_rsp,
                            accurate,
                            bucket,
                            reason,
                        });
                    } else {
                        let done = ok_both.fetch_add(1, Ordering::Relaxed) + 1;
                        if done.is_multiple_of(25) || i + 1 == total {
                            let _p = print_lock.lock().unwrap();
                            println!(
                                "[{:03}/{:03}] ... ok={done} flagged={} ({:.1}s)",
                                i + 1,
                                total,
                                flagged_count.load(Ordering::Relaxed),
                                t0.elapsed().as_secs_f64()
                            );
                        }
                    }
                }
            });
        }
    });

    let mut rows = results.into_inner().unwrap();
    rows.sort_by(|a, b| a.bucket.cmp(&b.bucket).then_with(|| a.name.cmp(&b.name)));

    let mut buckets: BTreeMap<String, Vec<&GameSweepRow>> = BTreeMap::new();
    for r in &rows {
        buckets.entry(r.bucket.clone()).or_default().push(r);
    }

    println!();
    println!(
        "=== SWEEP SUMMARY: {} OK, {} FLAGGED out of {} ROM(s) in {:.1}s ===",
        ok_both.load(Ordering::Relaxed),
        rows.len(),
        total,
        t0.elapsed().as_secs_f64()
    );
    for (bucket, items) in &buckets {
        println!("\n## {bucket} ({})", items.len());
        for r in items {
            println!("  - {:40} [{}]", r.name, r.reason);
            println!("      {:16}: {}", StackMode::Wasm.label(), r.wasm.short(frames));
            if let Some(t) = &r.wasm_no_wb {
                println!("      {:16}: {}", StackMode::WasmNoWb.label(), t.short(frames));
            }
            println!("      {:16}: {}", StackMode::DesktopHle.label(), r.desk.short(frames));
            if let Some(t) = &r.lle_cpu_rsp_hle {
                println!("      {:16}: {}", StackMode::LleCpuRspHle.label(), t.short(frames));
            }
            if let Some(t) = &r.fast_hle_lle_rsp {
                println!("      {:16}: {}", StackMode::FastHleLleRsp.label(), t.short(frames));
            }
            if let Some(t) = &r.accurate {
                println!("      {:16}: {}", StackMode::Accurate.label(), t.short(frames));
            }
            if !r.wasm.ucodes.is_empty() {
                println!("      ucodes          : {}", r.wasm.ucodes);
            }
        }
    }

    let _ = fs::create_dir_all(out_dir);
    let report_path = out_dir.join("sweep_health.tsv");
    let mut tsv = String::from(
        "bucket\tgame\treason\twasm_tag\twasm_syncs\twasm_last_draw\twasm_pc\tdesk_tag\tdesk_syncs\tdesk_last_draw\tlle_cpu_tag\tfast_lle_rsp_tag\tacc_tag\tucodes\n",
    );
    for r in &rows {
        tsv.push_str(&format!(
            "{}\t{}\t{}\t{}\t{}\t{}\t0x{:08X}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
            r.bucket,
            r.name,
            r.reason,
            r.wasm.status_tag(frames),
            r.wasm.rdp_full_syncs,
            r.wasm.last_draw_frame,
            r.wasm.pc_end as u32,
            r.desk.status_tag(frames),
            r.desk.rdp_full_syncs,
            r.desk.last_draw_frame,
            r.lle_cpu_rsp_hle.as_ref().map_or("-", |t| t.status_tag(frames)),
            r.fast_hle_lle_rsp.as_ref().map_or("-", |t| t.status_tag(frames)),
            r.accurate.as_ref().map_or("-", |t| t.status_tag(frames)),
            r.wasm.ucodes,
        ));
    }
    if fs::write(&report_path, tsv).is_ok() {
        println!("\nTSV report saved to: {}", report_path.display());
    }
}
