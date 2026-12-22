//! **Clean-room x86_64 machine-code assembler** for the 1-pass VR4300 baseline JIT.
//!
//! Emits compact native code directly into `forge_jit_memory::CodeMemory` with zero SSA/regalloc overhead (~200-400 host
//! instructions per guest instruction to compile).

#![cfg(all(target_arch = "x86_64", unix))]

/// 64-bit x86_64 general-purpose registers (encoded in standard 0..15 hardware order).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Reg {
    Rax = 0,
    Rcx = 1,
    Rdx = 2,
    Rbx = 3,
    Rsp = 4,
    Rbp = 5,
    Rsi = 6,
    Rdi = 7,
    R8 = 8,
    R9 = 9,
    R10 = 10,
    R11 = 11,
    R12 = 12,
    R13 = 13,
    R14 = 14,
    R15 = 15,
}

impl Reg {
    #[inline(always)]
    const fn low(self) -> u8 {
        (self as u8) & 7
    }

    #[inline(always)]
    const fn hi(self) -> bool {
        (self as u8) >= 8
    }
}

/// x86_64 condition codes (low nibble of `0x7x`, `0x0F 0x8x`, `0x0F 0x9x`, `0x0F 0x4x`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
#[allow(dead_code)]
pub enum Cc {
    O = 0x0,
    NO = 0x1,
    B = 0x2,
    AE = 0x3,
    E = 0x4,
    NE = 0x5,
    BE = 0x6,
    A = 0x7,
    S = 0x8,
    NS = 0x9,
    P = 0xA,
    NP = 0xB,
    L = 0xC,
    GE = 0xD,
    LE = 0xE,
    G = 0xF,
}

/// Forward/backward branch target label inside one assembled function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Label(usize);

struct Fixup {
    /// Whether the jump instruction sits in `cold` (true) or `hot` (false).
    from_cold: bool,
    /// Byte offset of the 4-byte `rel32` displacement inside its section.
    offset: usize,
    label: Label,
}

/// Patchable direct `jmp rel32` site emitted in `hot` for static block-to-block chaining.
#[derive(Clone, Copy, Debug)]
pub struct PendingLink {
    /// Byte offset of the 4-byte `rel32` inside `hot`.
    pub hot_offset: usize,
    /// Target `block_key(pc, mode)`.
    pub target_key: u64,
    /// Cold fallback label when `target_key` is not compiled/active.
    pub miss_label: Label,
}

/// Resolved direct-chain patch site in executable memory.
#[derive(Clone, Copy, Debug)]
pub struct ResolvedLink {
    /// Address of the 4-byte `rel32` immediate inside the `E9 rel32` instruction.
    pub patch_site: *mut u8,
    /// Target `block_key(pc, mode)`.
    pub target_key: u64,
    /// Address of the cold miss stub to restore on SMC invalidation.
    pub miss_target: *const u8,
}

/// One-pass x86_64 machine-code buffer with split `hot` and `cold` sections so cold stubs never pollute L1I/iTLB.
pub struct Asm {
    hot: Vec<u8>,
    cold: Vec<u8>,
    in_cold: bool,
    labels: Vec<Option<(bool, usize)>>,
    fixups: Vec<Fixup>,
    links: Vec<PendingLink>,
}

#[allow(dead_code)]
impl Asm {
    /// Creates a reusable split hot/cold assembler buffer.
    #[must_use]
    pub fn new() -> Self {
        Self {
            hot: Vec::with_capacity(2048),
            cold: Vec::with_capacity(2048),
            in_cold: false,
            labels: Vec::with_capacity(64),
            fixups: Vec::with_capacity(64),
            links: Vec::with_capacity(4),
        }
    }

    /// Clears both sections for the next block without releasing heap capacity.
    pub fn clear(&mut self) {
        self.hot.clear();
        self.cold.clear();
        self.in_cold = false;
        self.labels.clear();
        self.fixups.clear();
        self.links.clear();
    }

    /// Switches emission to the cold stub section.
    #[inline(always)]
    pub fn enter_cold(&mut self) {
        self.in_cold = true;
    }

    /// Switches emission back to the dense hot section.
    #[inline(always)]
    pub fn enter_hot(&mut self) {
        self.in_cold = false;
    }

    #[inline(always)]
    fn cur(&self) -> &Vec<u8> {
        if self.in_cold { &self.cold } else { &self.hot }
    }

    #[inline(always)]
    fn cur_mut(&mut self) -> &mut Vec<u8> {
        if self.in_cold { &mut self.cold } else { &mut self.hot }
    }

    /// Allocates an unbound label.
    #[inline]
    pub fn label(&mut self) -> Label {
        let id = self.labels.len();
        self.labels.push(None);
        Label(id)
    }

    /// Binds `label` to the current offset in the active section (`hot` or `cold`).
    #[inline]
    pub fn bind(&mut self, label: Label) {
        debug_assert!(self.labels[label.0].is_none(), "label bound twice");
        self.labels[label.0] = Some((self.in_cold, self.cur().len()));
    }

    /// Emits a patchable 5-byte direct `jmp rel32` in `hot` targeting `miss_label` initially and linked to `target_key`.
    pub fn jmp_link(&mut self, target_key: u64, miss_label: Label) {
        debug_assert!(!self.in_cold, "jmp_link must be emitted in hot section");
        self.emit(0xE9);
        let offset = self.hot.len();
        self.emit_i32(0);
        self.fixups.push(Fixup { from_cold: false, offset, label: miss_label });
        self.links.push(PendingLink { hot_offset: offset, target_key, miss_label });
    }

    /// Resolves all label fixups for a single-section (`hot`-only) buffer (used by tests and standalone trampolines).
    pub fn finish(&mut self) -> &[u8] {
        debug_assert!(self.cold.is_empty(), "finish() only for single-section hot code");
        for f in &self.fixups {
            let (is_cold, target) = self.labels[f.label.0].expect("unbound x64 label");
            debug_assert!(!is_cold && !f.from_cold);
            let next_ip = f.offset + 4;
            let rel = (target as isize - next_ip as isize) as i32;
            self.hot[f.offset..f.offset + 4].copy_from_slice(&rel.to_le_bytes());
        }
        &self.hot
    }

    #[inline(always)]
    fn emit(&mut self, b: u8) {
        self.cur_mut().push(b);
    }

    #[inline(always)]
    fn emit_u32(&mut self, v: u32) {
        self.cur_mut().extend_from_slice(&v.to_le_bytes());
    }

    #[inline(always)]
    fn emit_i32(&mut self, v: i32) {
        self.cur_mut().extend_from_slice(&v.to_le_bytes());
    }

    #[inline(always)]
    fn emit_u64(&mut self, v: u64) {
        self.cur_mut().extend_from_slice(&v.to_le_bytes());
    }

    /// Emits REX prefix when `w` or any extension bit (`r`, `x`, `b`) or `force` is set.
    #[inline(always)]
    fn rex(&mut self, w: bool, r: bool, x: bool, b: bool, force: bool) {
        let bits = (u8::from(w) << 3) | (u8::from(r) << 2) | (u8::from(x) << 1) | u8::from(b);
        if bits != 0 || force {
            self.emit(0x40 | bits);
        }
    }

    /// Emits ModRM for register-register (`mod = 11`).
    #[inline(always)]
    fn modrm_rr(&mut self, reg: u8, rm: Reg) {
        self.emit(0xC0 | ((reg & 7) << 3) | rm.low());
    }

    /// Emits ModRM (+ SIB if needed) + displacement for `[base + disp]`.
    #[inline(always)]
    fn modrm_mem(&mut self, reg: u8, base: Reg, disp: i32) {
        let reg_bits = (reg & 7) << 3;
        let base_low = base.low();
        let need_sib = base_low == 4; // Rsp or R12
        if disp == 0 && base_low != 5 {
            // mod = 00 (Rbp/R13 need disp8=0)
            self.emit(reg_bits | base_low);
            if need_sib {
                self.emit(0x24);
            }
        } else if (-128..=127).contains(&disp) {
            self.emit(0x40 | reg_bits | base_low);
            if need_sib {
                self.emit(0x24);
            }
            self.emit(disp as u8);
        } else {
            self.emit(0x80 | reg_bits | base_low);
            if need_sib {
                self.emit(0x24);
            }
            self.emit_i32(disp);
        }
    }

    /// Emits ModRM + SIB + displacement for `[base + index * scale + disp]` (`scale` in `{1, 2, 4, 8}`, `index != Rsp`).
    #[inline(always)]
    fn modrm_sib(&mut self, reg: u8, base: Reg, index: Reg, scale: u8, disp: i32) {
        debug_assert!(index != Reg::Rsp, "RSP cannot be SIB index");
        let ss = match scale {
            1 => 0u8,
            2 => 1,
            4 => 2,
            8 => 3,
            _ => unreachable!("invalid SIB scale"),
        };
        let reg_bits = (reg & 7) << 3;
        let base_low = base.low();
        let sib = (ss << 6) | (index.low() << 3) | base_low;
        if disp == 0 && base_low != 5 {
            self.emit(reg_bits | 4);
            self.emit(sib);
        } else if (-128..=127).contains(&disp) {
            self.emit(0x40 | reg_bits | 4);
            self.emit(sib);
            self.emit(disp as u8);
        } else {
            self.emit(0x80 | reg_bits | 4);
            self.emit(sib);
            self.emit_i32(disp);
        }
    }

    // ---- Stack / Control ----

    pub fn push(&mut self, r: Reg) {
        if r.hi() {
            self.emit(0x41);
        }
        self.emit(0x50 | r.low());
    }

    pub fn pop(&mut self, r: Reg) {
        if r.hi() {
            self.emit(0x41);
        }
        self.emit(0x58 | r.low());
    }

    pub fn ret(&mut self) {
        self.emit(0xC3);
    }

    pub fn jmp(&mut self, label: Label) {
        self.emit(0xE9);
        let offset = self.cur().len();
        let from_cold = self.in_cold;
        self.emit_i32(0);
        self.fixups.push(Fixup { from_cold, offset, label });
    }

    pub fn jcc(&mut self, cc: Cc, label: Label) {
        self.emit(0x0F);
        self.emit(0x80 | (cc as u8));
        let offset = self.cur().len();
        let from_cold = self.in_cold;
        self.emit_i32(0);
        self.fixups.push(Fixup { from_cold, offset, label });
    }

    pub fn jmp_r(&mut self, r: Reg) {
        self.rex(false, false, false, r.hi(), false);
        self.emit(0xFF);
        self.modrm_rr(4, r);
    }

    pub fn jmp_rm64(&mut self, base: Reg, disp: i32) {
        self.rex(false, false, false, base.hi(), false);
        self.emit(0xFF);
        self.modrm_mem(4, base, disp);
    }

    pub fn jmp_rm64_idx(&mut self, base: Reg, index: Reg, scale: u8, disp: i32) {
        self.rex(false, false, index.hi(), base.hi(), false);
        self.emit(0xFF);
        self.modrm_sib(4, base, index, scale, disp);
    }

    pub fn call_r(&mut self, r: Reg) {
        self.rex(false, false, false, r.hi(), false);
        self.emit(0xFF);
        self.modrm_rr(2, r);
    }

    pub fn call_rm64(&mut self, base: Reg, disp: i32) {
        self.rex(false, false, false, base.hi(), false);
        self.emit(0xFF);
        self.modrm_mem(2, base, disp);
    }

    // ---- Moves & Loads/Stores ----

    pub fn mov64_rr(&mut self, dst: Reg, src: Reg) {
        if dst == src {
            return;
        }
        self.rex(true, src.hi(), false, dst.hi(), false);
        self.emit(0x89);
        self.modrm_rr(src as u8, dst);
    }

    /// 32-bit move (zero-extends into 64-bit `dst`).
    pub fn mov32_rr(&mut self, dst: Reg, src: Reg) {
        self.rex(false, src.hi(), false, dst.hi(), false);
        self.emit(0x89);
        self.modrm_rr(src as u8, dst);
    }

    /// Sign-extends 32-bit `src` into 64-bit `dst` (`movsxd dst, src32`).
    pub fn movsxd(&mut self, dst: Reg, src: Reg) {
        self.rex(true, dst.hi(), false, src.hi(), false);
        self.emit(0x63);
        self.modrm_rr(dst as u8, src);
    }

    /// Loads immediate 32-bit value into `dst` (zero-extended to 64-bit).
    pub fn mov32_ri(&mut self, dst: Reg, imm: u32) {
        if imm == 0 {
            self.xor32_rr(dst, dst);
            return;
        }
        self.rex(false, false, false, dst.hi(), false);
        self.emit(0xB8 | dst.low());
        self.emit_u32(imm);
    }

    /// Loads immediate 64-bit value into `dst` using the shortest encoding.
    pub fn mov64_ri(&mut self, dst: Reg, imm: u64) {
        if imm == 0 {
            self.xor32_rr(dst, dst);
        } else if imm <= u64::from(u32::MAX) {
            self.mov32_ri(dst, imm as u32);
        } else if (imm as i64) >= i64::from(i32::MIN) && (imm as i64) <= i64::from(i32::MAX) {
            self.rex(true, false, false, dst.hi(), false);
            self.emit(0xC7);
            self.modrm_rr(0, dst);
            self.emit_i32(imm as i32);
        } else {
            self.rex(true, false, false, dst.hi(), false);
            self.emit(0xB8 | dst.low());
            self.emit_u64(imm);
        }
    }

    pub fn lea64(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.rex(true, dst.hi(), false, base.hi(), false);
        self.emit(0x8D);
        self.modrm_mem(dst as u8, base, disp);
    }

    pub fn lea32(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.rex(false, dst.hi(), false, base.hi(), false);
        self.emit(0x8D);
        self.modrm_mem(dst as u8, base, disp);
    }

    pub fn mov64_rm(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.rex(true, dst.hi(), false, base.hi(), false);
        self.emit(0x8B);
        self.modrm_mem(dst as u8, base, disp);
    }

    pub fn mov64_mr(&mut self, base: Reg, disp: i32, src: Reg) {
        self.rex(true, src.hi(), false, base.hi(), false);
        self.emit(0x89);
        self.modrm_mem(src as u8, base, disp);
    }

    pub fn mov32_rm(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.rex(false, dst.hi(), false, base.hi(), false);
        self.emit(0x8B);
        self.modrm_mem(dst as u8, base, disp);
    }

    pub fn mov32_mr(&mut self, base: Reg, disp: i32, src: Reg) {
        self.rex(false, src.hi(), false, base.hi(), false);
        self.emit(0x89);
        self.modrm_mem(src as u8, base, disp);
    }

    pub fn movsxd_rm(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.rex(true, dst.hi(), false, base.hi(), false);
        self.emit(0x63);
        self.modrm_mem(dst as u8, base, disp);
    }

    pub fn mov64_mi32(&mut self, base: Reg, disp: i32, imm: i32) {
        self.rex(true, false, false, base.hi(), false);
        self.emit(0xC7);
        self.modrm_mem(0, base, disp);
        self.emit_i32(imm);
    }

    pub fn mov32_mi(&mut self, base: Reg, disp: i32, imm: u32) {
        self.rex(false, false, false, base.hi(), false);
        self.emit(0xC7);
        self.modrm_mem(0, base, disp);
        self.emit_u32(imm);
    }

    pub fn mov8_mi(&mut self, base: Reg, disp: i32, imm: u8) {
        self.rex(false, false, false, base.hi(), false);
        self.emit(0xC6);
        self.modrm_mem(0, base, disp);
        self.emit(imm);
    }

    // Indexed loads & stores (`[base + index * scale + disp]`)

    pub fn mov64_rm_idx(&mut self, dst: Reg, base: Reg, index: Reg, scale: u8, disp: i32) {
        self.rex(true, dst.hi(), index.hi(), base.hi(), false);
        self.emit(0x8B);
        self.modrm_sib(dst as u8, base, index, scale, disp);
    }

    pub fn mov64_mr_idx(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, src: Reg) {
        self.rex(true, src.hi(), index.hi(), base.hi(), false);
        self.emit(0x89);
        self.modrm_sib(src as u8, base, index, scale, disp);
    }

    pub fn mov32_rm_idx(&mut self, dst: Reg, base: Reg, index: Reg, scale: u8, disp: i32) {
        self.rex(false, dst.hi(), index.hi(), base.hi(), false);
        self.emit(0x8B);
        self.modrm_sib(dst as u8, base, index, scale, disp);
    }

    pub fn movsxd_rm_idx(&mut self, dst: Reg, base: Reg, index: Reg, scale: u8, disp: i32) {
        self.rex(true, dst.hi(), index.hi(), base.hi(), false);
        self.emit(0x63);
        self.modrm_sib(dst as u8, base, index, scale, disp);
    }

    pub fn mov32_mr_idx(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, src: Reg) {
        self.rex(false, src.hi(), index.hi(), base.hi(), false);
        self.emit(0x89);
        self.modrm_sib(src as u8, base, index, scale, disp);
    }

    pub fn movzx16_rm_idx(&mut self, dst: Reg, base: Reg, index: Reg, scale: u8, disp: i32) {
        self.rex(false, dst.hi(), index.hi(), base.hi(), false);
        self.emit(0x0F);
        self.emit(0xB7);
        self.modrm_sib(dst as u8, base, index, scale, disp);
    }

    pub fn movsx16_rm_idx(&mut self, dst: Reg, base: Reg, index: Reg, scale: u8, disp: i32) {
        self.rex(true, dst.hi(), index.hi(), base.hi(), false);
        self.emit(0x0F);
        self.emit(0xBF);
        self.modrm_sib(dst as u8, base, index, scale, disp);
    }

    pub fn mov16_mr_idx(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, src: Reg) {
        self.emit(0x66);
        self.rex(false, src.hi(), index.hi(), base.hi(), false);
        self.emit(0x89);
        self.modrm_sib(src as u8, base, index, scale, disp);
    }

    pub fn movzx8_rm_idx(&mut self, dst: Reg, base: Reg, index: Reg, scale: u8, disp: i32) {
        self.rex(false, dst.hi(), index.hi(), base.hi(), false);
        self.emit(0x0F);
        self.emit(0xB6);
        self.modrm_sib(dst as u8, base, index, scale, disp);
    }

    pub fn movsx8_rm_idx(&mut self, dst: Reg, base: Reg, index: Reg, scale: u8, disp: i32) {
        self.rex(true, dst.hi(), index.hi(), base.hi(), false);
        self.emit(0x0F);
        self.emit(0xBE);
        self.modrm_sib(dst as u8, base, index, scale, disp);
    }

    pub fn mov8_mr_idx(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, src: Reg) {
        let force = matches!(src, Reg::Rsp | Reg::Rbp | Reg::Rsi | Reg::Rdi);
        self.rex(false, src.hi(), index.hi(), base.hi(), force);
        self.emit(0x88);
        self.modrm_sib(src as u8, base, index, scale, disp);
    }

    pub fn or32_mi_idx(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, imm: u32) {
        self.rex(false, false, index.hi(), base.hi(), false);
        if (imm as i32) >= -128 && (imm as i32) <= 127 {
            self.emit(0x83);
            self.modrm_sib(1, base, index, scale, disp);
            self.emit(imm as u8);
        } else {
            self.emit(0x81);
            self.modrm_sib(1, base, index, scale, disp);
            self.emit_u32(imm);
        }
    }

    // ---- ALU (64-bit & 32-bit) ----

    fn alu64_rr(&mut self, op: u8, dst: Reg, src: Reg) {
        self.rex(true, src.hi(), false, dst.hi(), false);
        self.emit(op);
        self.modrm_rr(src as u8, dst);
    }

    fn alu32_rr(&mut self, op: u8, dst: Reg, src: Reg) {
        self.rex(false, src.hi(), false, dst.hi(), false);
        self.emit(op);
        self.modrm_rr(src as u8, dst);
    }

    fn alu64_rm(&mut self, op: u8, dst: Reg, base: Reg, disp: i32) {
        self.rex(true, dst.hi(), false, base.hi(), false);
        self.emit(op);
        self.modrm_mem(dst as u8, base, disp);
    }

    fn alu32_rm(&mut self, op: u8, dst: Reg, base: Reg, disp: i32) {
        self.rex(false, dst.hi(), false, base.hi(), false);
        self.emit(op);
        self.modrm_mem(dst as u8, base, disp);
    }

    fn alu64_ri(&mut self, ext: u8, dst: Reg, imm: i32) {
        self.rex(true, false, false, dst.hi(), false);
        if (-128..=127).contains(&imm) {
            self.emit(0x83);
            self.modrm_rr(ext, dst);
            self.emit(imm as u8);
        } else {
            self.emit(0x81);
            self.modrm_rr(ext, dst);
            self.emit_i32(imm);
        }
    }

    fn alu32_ri(&mut self, ext: u8, dst: Reg, imm: i32) {
        self.rex(false, false, false, dst.hi(), false);
        if (-128..=127).contains(&imm) {
            self.emit(0x83);
            self.modrm_rr(ext, dst);
            self.emit(imm as u8);
        } else {
            self.emit(0x81);
            self.modrm_rr(ext, dst);
            self.emit_i32(imm);
        }
    }

    pub fn add64_rr(&mut self, dst: Reg, src: Reg) {
        self.alu64_rr(0x01, dst, src);
    }
    pub fn sub64_rr(&mut self, dst: Reg, src: Reg) {
        self.alu64_rr(0x29, dst, src);
    }
    pub fn and64_rr(&mut self, dst: Reg, src: Reg) {
        self.alu64_rr(0x21, dst, src);
    }
    pub fn or64_rr(&mut self, dst: Reg, src: Reg) {
        self.alu64_rr(0x09, dst, src);
    }
    pub fn xor64_rr(&mut self, dst: Reg, src: Reg) {
        self.alu64_rr(0x31, dst, src);
    }
    pub fn cmp64_rr(&mut self, a: Reg, b: Reg) {
        self.alu64_rr(0x39, a, b);
    }

    pub fn add32_rr(&mut self, dst: Reg, src: Reg) {
        self.alu32_rr(0x01, dst, src);
    }
    pub fn sub32_rr(&mut self, dst: Reg, src: Reg) {
        self.alu32_rr(0x29, dst, src);
    }
    pub fn and32_rr(&mut self, dst: Reg, src: Reg) {
        self.alu32_rr(0x21, dst, src);
    }
    pub fn or32_rr(&mut self, dst: Reg, src: Reg) {
        self.alu32_rr(0x09, dst, src);
    }
    pub fn xor32_rr(&mut self, dst: Reg, src: Reg) {
        self.alu32_rr(0x31, dst, src);
    }
    pub fn cmp32_rr(&mut self, a: Reg, b: Reg) {
        self.alu32_rr(0x39, a, b);
    }

    pub fn add64_rm(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.alu64_rm(0x03, dst, base, disp);
    }
    pub fn sub64_rm(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.alu64_rm(0x2B, dst, base, disp);
    }
    pub fn and64_rm(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.alu64_rm(0x23, dst, base, disp);
    }
    pub fn or64_rm(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.alu64_rm(0x0B, dst, base, disp);
    }
    pub fn xor64_rm(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.alu64_rm(0x33, dst, base, disp);
    }
    pub fn cmp64_rm(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.alu64_rm(0x3B, dst, base, disp);
    }

    pub fn add32_rm(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.alu32_rm(0x03, dst, base, disp);
    }
    pub fn or32_rm(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.alu32_rm(0x0B, dst, base, disp);
    }
    pub fn sub32_rm(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.alu32_rm(0x2B, dst, base, disp);
    }

    pub fn add64_ri(&mut self, dst: Reg, imm: i32) {
        if imm != 0 {
            self.alu64_ri(0, dst, imm);
        }
    }
    pub fn or64_ri(&mut self, dst: Reg, imm: i32) {
        self.alu64_ri(1, dst, imm);
    }
    pub fn and64_ri(&mut self, dst: Reg, imm: i32) {
        self.alu64_ri(4, dst, imm);
    }
    pub fn sub64_ri(&mut self, dst: Reg, imm: i32) {
        if imm != 0 {
            self.alu64_ri(5, dst, imm);
        }
    }
    pub fn xor64_ri(&mut self, dst: Reg, imm: i32) {
        self.alu64_ri(6, dst, imm);
    }
    pub fn cmp64_ri(&mut self, dst: Reg, imm: i32) {
        self.alu64_ri(7, dst, imm);
    }

    pub fn add32_ri(&mut self, dst: Reg, imm: i32) {
        if imm != 0 {
            self.alu32_ri(0, dst, imm);
        }
    }
    pub fn or32_ri(&mut self, dst: Reg, imm: i32) {
        self.alu32_ri(1, dst, imm);
    }
    pub fn and32_ri(&mut self, dst: Reg, imm: i32) {
        self.alu32_ri(4, dst, imm);
    }
    pub fn sub32_ri(&mut self, dst: Reg, imm: i32) {
        if imm != 0 {
            self.alu32_ri(5, dst, imm);
        }
    }
    pub fn xor32_ri(&mut self, dst: Reg, imm: i32) {
        self.alu32_ri(6, dst, imm);
    }
    pub fn cmp32_ri(&mut self, dst: Reg, imm: i32) {
        self.alu32_ri(7, dst, imm);
    }

    pub fn cmp32_mi(&mut self, base: Reg, disp: i32, imm: u32) {
        self.rex(false, false, false, base.hi(), false);
        self.emit(0x81);
        self.modrm_mem(7, base, disp);
        self.emit_u32(imm);
    }

    pub fn add64_mr(&mut self, base: Reg, disp: i32, src: Reg) {
        self.rex(true, src.hi(), false, base.hi(), false);
        self.emit(0x01);
        self.modrm_mem(src as u8, base, disp);
    }

    pub fn cmp64_mr(&mut self, base: Reg, disp: i32, src: Reg) {
        self.rex(true, src.hi(), false, base.hi(), false);
        self.emit(0x39);
        self.modrm_mem(src as u8, base, disp);
    }

    pub fn cmp64_mr_idx(&mut self, base: Reg, index: Reg, scale: u8, disp: i32, src: Reg) {
        self.rex(true, src.hi(), index.hi(), base.hi(), false);
        self.emit(0x39);
        self.modrm_sib(src as u8, base, index, scale, disp);
    }

    pub fn test64_rr(&mut self, a: Reg, b: Reg) {
        self.rex(true, b.hi(), false, a.hi(), false);
        self.emit(0x85);
        self.modrm_rr(b as u8, a);
    }

    pub fn test32_ri(&mut self, dst: Reg, imm: u32) {
        self.rex(false, false, false, dst.hi(), false);
        self.emit(0xF7);
        self.modrm_rr(0, dst);
        self.emit_u32(imm);
    }

    pub fn test64_ri32(&mut self, dst: Reg, imm: i32) {
        self.rex(true, false, false, dst.hi(), false);
        self.emit(0xF7);
        self.modrm_rr(0, dst);
        self.emit_i32(imm);
    }

    pub fn add64_mi(&mut self, base: Reg, disp: i32, imm: i32) {
        self.rex(true, false, false, base.hi(), false);
        if (-128..=127).contains(&imm) {
            self.emit(0x83);
            self.modrm_mem(0, base, disp);
            self.emit(imm as u8);
        } else {
            self.emit(0x81);
            self.modrm_mem(0, base, disp);
            self.emit_i32(imm);
        }
    }

    pub fn sub32_mi(&mut self, base: Reg, disp: i32, imm: i32) {
        self.rex(false, false, false, base.hi(), false);
        if (-128..=127).contains(&imm) {
            self.emit(0x83);
            self.modrm_mem(5, base, disp);
            self.emit(imm as u8);
        } else {
            self.emit(0x81);
            self.modrm_mem(5, base, disp);
            self.emit_i32(imm);
        }
    }

    pub fn not64(&mut self, dst: Reg) {
        self.rex(true, false, false, dst.hi(), false);
        self.emit(0xF7);
        self.modrm_rr(2, dst);
    }

    /// 32-bit byte swap (`bswap r32`, zero-extends upper 32 bits).
    pub fn bswap32(&mut self, dst: Reg) {
        self.rex(false, false, false, dst.hi(), false);
        self.emit(0x0F);
        self.emit(0xC8 | dst.low());
    }

    /// 64-bit byte swap (`bswap r64`).
    pub fn bswap64(&mut self, dst: Reg) {
        self.rex(true, false, false, dst.hi(), false);
        self.emit(0x0F);
        self.emit(0xC8 | dst.low());
    }

    /// 16-bit byte swap in low half (`rol r16, 8`).
    pub fn bswap16(&mut self, dst: Reg) {
        self.emit(0x66);
        self.rex(false, false, false, dst.hi(), false);
        self.emit(0xC1);
        self.modrm_rr(0, dst);
        self.emit(8);
    }

    /// Bit test in 64-bit register (`bt r/m64, r64`): sets CF to bit `(bit_reg & 63)` of `value`.
    pub fn bt64_rr(&mut self, value: Reg, bit_reg: Reg) {
        self.rex(true, bit_reg.hi(), false, value.hi(), false);
        self.emit(0x0F);
        self.emit(0xA3);
        self.modrm_rr(bit_reg as u8, value);
    }

    /// Bit test in memory (`bt dword [base + disp], bit_reg`): sets CF to bit value.
    pub fn bt32_mr(&mut self, base: Reg, disp: i32, bit_reg: Reg) {
        self.rex(false, bit_reg.hi(), false, base.hi(), false);
        self.emit(0x0F);
        self.emit(0xA3);
        self.modrm_mem(bit_reg as u8, base, disp);
    }

    /// Bit test and set in memory (`bts dword [base + disp], bit_reg`): sets bit and copies old value to CF.
    pub fn bts32_mr(&mut self, base: Reg, disp: i32, bit_reg: Reg) {
        self.rex(false, bit_reg.hi(), false, base.hi(), false);
        self.emit(0x0F);
        self.emit(0xAB);
        self.modrm_mem(bit_reg as u8, base, disp);
    }

    // ---- SSE2 Scalar Float/Double (xmm0..xmm7) ----

    fn sse_xm(&mut self, prefix: Option<u8>, op: u8, xmm: u8, base: Reg, disp: i32) {
        if let Some(p) = prefix {
            self.emit(p);
        }
        self.rex(false, xmm >= 8, false, base.hi(), false);
        self.emit(0x0F);
        self.emit(op);
        self.modrm_mem(xmm & 7, base, disp);
    }

    pub fn movss_xm(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.sse_xm(Some(0xF3), 0x10, xmm, base, disp);
    }
    pub fn movss_mx(&mut self, base: Reg, disp: i32, xmm: u8) {
        self.sse_xm(Some(0xF3), 0x11, xmm, base, disp);
    }
    pub fn addss_xm(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.sse_xm(Some(0xF3), 0x58, xmm, base, disp);
    }
    pub fn subss_xm(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.sse_xm(Some(0xF3), 0x5C, xmm, base, disp);
    }
    pub fn mulss_xm(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.sse_xm(Some(0xF3), 0x59, xmm, base, disp);
    }
    pub fn divss_xm(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.sse_xm(Some(0xF3), 0x5E, xmm, base, disp);
    }
    pub fn sqrtss_xm(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.sse_xm(Some(0xF3), 0x51, xmm, base, disp);
    }
    pub fn ucomiss_xm(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.sse_xm(None, 0x2E, xmm, base, disp);
    }

    pub fn movsd_xm(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.sse_xm(Some(0xF2), 0x10, xmm, base, disp);
    }
    pub fn movsd_mx(&mut self, base: Reg, disp: i32, xmm: u8) {
        self.sse_xm(Some(0xF2), 0x11, xmm, base, disp);
    }
    pub fn addsd_xm(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.sse_xm(Some(0xF2), 0x58, xmm, base, disp);
    }
    pub fn subsd_xm(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.sse_xm(Some(0xF2), 0x5C, xmm, base, disp);
    }
    pub fn mulsd_xm(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.sse_xm(Some(0xF2), 0x59, xmm, base, disp);
    }
    pub fn divsd_xm(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.sse_xm(Some(0xF2), 0x5E, xmm, base, disp);
    }
    pub fn sqrtsd_xm(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.sse_xm(Some(0xF2), 0x51, xmm, base, disp);
    }
    pub fn ucomisd_xm(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.sse_xm(Some(0x66), 0x2E, xmm, base, disp);
    }

    pub fn cvtss2sd_xm(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.sse_xm(Some(0xF3), 0x5A, xmm, base, disp);
    }
    pub fn cvtsd2ss_xm(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.sse_xm(Some(0xF2), 0x5A, xmm, base, disp);
    }
    pub fn cvtsi2ss_xm32(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.sse_xm(Some(0xF3), 0x2A, xmm, base, disp);
    }
    pub fn cvtsi2sd_xm32(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.sse_xm(Some(0xF2), 0x2A, xmm, base, disp);
    }

    pub fn cvtsi2ss_xm64(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.emit(0xF3);
        self.rex(true, xmm >= 8, false, base.hi(), false);
        self.emit(0x0F);
        self.emit(0x2A);
        self.modrm_mem(xmm & 7, base, disp);
    }

    pub fn cvtsi2sd_xm64(&mut self, xmm: u8, base: Reg, disp: i32) {
        self.emit(0xF2);
        self.rex(true, xmm >= 8, false, base.hi(), false);
        self.emit(0x0F);
        self.emit(0x2A);
        self.modrm_mem(xmm & 7, base, disp);
    }

    pub fn cvttss2si_r32m(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.emit(0xF3);
        self.rex(false, dst.hi(), false, base.hi(), false);
        self.emit(0x0F);
        self.emit(0x2C);
        self.modrm_mem(dst as u8, base, disp);
    }

    pub fn cvttsd2si_r32m(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.emit(0xF2);
        self.rex(false, dst.hi(), false, base.hi(), false);
        self.emit(0x0F);
        self.emit(0x2C);
        self.modrm_mem(dst as u8, base, disp);
    }

    pub fn cvtss2si_r32m(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.emit(0xF3);
        self.rex(false, dst.hi(), false, base.hi(), false);
        self.emit(0x0F);
        self.emit(0x2D);
        self.modrm_mem(dst as u8, base, disp);
    }

    pub fn cvtsd2si_r32m(&mut self, dst: Reg, base: Reg, disp: i32) {
        self.emit(0xF2);
        self.rex(false, dst.hi(), false, base.hi(), false);
        self.emit(0x0F);
        self.emit(0x2D);
        self.modrm_mem(dst as u8, base, disp);
    }

    pub fn or32_mi(&mut self, base: Reg, disp: i32, imm: u32) {
        self.rex(false, false, false, base.hi(), false);
        self.emit(0x81);
        self.modrm_mem(1, base, disp);
        self.emit_u32(imm);
    }

    pub fn and32_mi(&mut self, base: Reg, disp: i32, imm: u32) {
        self.rex(false, false, false, base.hi(), false);
        self.emit(0x81);
        self.modrm_mem(4, base, disp);
        self.emit_u32(imm);
    }

    // ---- Shifts & Rotates ----

    fn shift64_imm(&mut self, ext: u8, dst: Reg, imm: u8) {
        if imm == 0 {
            return;
        }
        self.rex(true, false, false, dst.hi(), false);
        if imm == 1 {
            self.emit(0xD1);
            self.modrm_rr(ext, dst);
        } else {
            self.emit(0xC1);
            self.modrm_rr(ext, dst);
            self.emit(imm);
        }
    }

    fn shift32_imm(&mut self, ext: u8, dst: Reg, imm: u8) {
        if imm == 0 {
            return;
        }
        self.rex(false, false, false, dst.hi(), false);
        if imm == 1 {
            self.emit(0xD1);
            self.modrm_rr(ext, dst);
        } else {
            self.emit(0xC1);
            self.modrm_rr(ext, dst);
            self.emit(imm);
        }
    }

    fn shift64_cl(&mut self, ext: u8, dst: Reg) {
        self.rex(true, false, false, dst.hi(), false);
        self.emit(0xD3);
        self.modrm_rr(ext, dst);
    }

    fn shift32_cl(&mut self, ext: u8, dst: Reg) {
        self.rex(false, false, false, dst.hi(), false);
        self.emit(0xD3);
        self.modrm_rr(ext, dst);
    }

    pub fn rol64_imm(&mut self, dst: Reg, imm: u8) {
        self.shift64_imm(0, dst, imm);
    }
    pub fn ror64_imm(&mut self, dst: Reg, imm: u8) {
        self.shift64_imm(1, dst, imm);
    }
    pub fn shl64_imm(&mut self, dst: Reg, imm: u8) {
        self.shift64_imm(4, dst, imm);
    }
    pub fn shr64_imm(&mut self, dst: Reg, imm: u8) {
        self.shift64_imm(5, dst, imm);
    }
    pub fn sar64_imm(&mut self, dst: Reg, imm: u8) {
        self.shift64_imm(7, dst, imm);
    }

    pub fn ror32_imm(&mut self, dst: Reg, imm: u8) {
        self.shift32_imm(1, dst, imm);
    }
    pub fn shl32_imm(&mut self, dst: Reg, imm: u8) {
        self.shift32_imm(4, dst, imm);
    }
    pub fn shr32_imm(&mut self, dst: Reg, imm: u8) {
        self.shift32_imm(5, dst, imm);
    }
    pub fn sar32_imm(&mut self, dst: Reg, imm: u8) {
        self.shift32_imm(7, dst, imm);
    }

    /// Signed 64-bit multiply: `rdx:rax = rax * src` (`imul r64`).
    pub fn imul64_r(&mut self, src: Reg) {
        self.rex(true, false, false, src.hi(), false);
        self.emit(0xF7);
        self.modrm_rr(5, src);
    }

    /// Unsigned 64-bit multiply: `rdx:rax = rax * src` (`mul r64`).
    pub fn mul64_r(&mut self, src: Reg) {
        self.rex(true, false, false, src.hi(), false);
        self.emit(0xF7);
        self.modrm_rr(4, src);
    }

    /// Unsigned 64-bit division: `rax = rdx:rax / src`, and `rdx` is the rest (`div r64`).
    pub fn div64_r(&mut self, src: Reg) {
        self.rex(true, false, false, src.hi(), false);
        self.emit(0xF7);
        self.modrm_rr(6, src);
    }

    pub fn shl64_cl(&mut self, dst: Reg) {
        self.shift64_cl(4, dst);
    }
    pub fn shr64_cl(&mut self, dst: Reg) {
        self.shift64_cl(5, dst);
    }
    pub fn sar64_cl(&mut self, dst: Reg) {
        self.shift64_cl(7, dst);
    }

    pub fn shl32_cl(&mut self, dst: Reg) {
        self.shift32_cl(4, dst);
    }
    pub fn shr32_cl(&mut self, dst: Reg) {
        self.shift32_cl(5, dst);
    }
    pub fn sar32_cl(&mut self, dst: Reg) {
        self.shift32_cl(7, dst);
    }

    // ---- Conditional set / move ----

    pub fn setcc(&mut self, cc: Cc, dst: Reg) {
        let force = matches!(dst, Reg::Rsp | Reg::Rbp | Reg::Rsi | Reg::Rdi);
        self.rex(false, false, false, dst.hi(), force);
        self.emit(0x0F);
        self.emit(0x90 | (cc as u8));
        self.modrm_rr(0, dst);
    }

    pub fn movzx64_r8(&mut self, dst: Reg, src: Reg) {
        let force = matches!(src, Reg::Rsp | Reg::Rbp | Reg::Rsi | Reg::Rdi);
        self.rex(false, dst.hi(), false, src.hi(), force);
        self.emit(0x0F);
        self.emit(0xB6);
        self.modrm_rr(dst as u8, src);
    }

    pub fn cmov64(&mut self, cc: Cc, dst: Reg, src: Reg) {
        self.rex(true, dst.hi(), false, src.hi(), false);
        self.emit(0x0F);
        self.emit(0x40 | (cc as u8));
        self.modrm_rr(dst as u8, src);
    }
}

impl Default for Asm {
    fn default() -> Self {
        Self::new()
    }
}

/// Contiguous dual-arena RWX code heap (`[0..hot_cap]` = dense hot code with THP hint, `[hot_cap..total]` = cold stubs).
///
/// Keeping both arenas inside one `< 64 MB` mapping lets every hot<->cold jump and direct block-to-block link use a single
/// 5/6-byte `rel32` displacement, while keeping cold stubs completely out of hot L1I cache lines and iTLB pages.
pub struct DualCodeHeap {
    base: *mut u8,
    total_size: usize,
    hot_cap: usize,
    hot_used: usize,
    cold_used: usize,
    trampolines_end: usize,
}

impl DualCodeHeap {
    /// Reserves `total_size` bytes (minimum 2 MB; 25% hot arena, 75% cold arena) with `MADV_HUGEPAGE` on Linux.
    pub fn new(total_size: usize) -> Option<Self> {
        let total_size = total_size.max(4 << 20);
        let hot_cap = (total_size / 4).max(1 << 20);
        // SAFETY: anonymous RWX mapping with no file descriptor; checked against MAP_FAILED below.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                total_size,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return None;
        }
        #[cfg(target_os = "linux")]
        // SAFETY: `ptr..ptr+hot_cap` is a valid mapping returned by `mmap`.
        unsafe {
            libc::madvise(ptr, hot_cap, libc::MADV_HUGEPAGE);
        }
        Some(Self {
            base: ptr.cast::<u8>(),
            total_size,
            hot_cap,
            hot_used: 0,
            cold_used: 0,
            trampolines_end: 0,
        })
    }

    #[must_use]
    pub const fn hot_used(&self) -> usize {
        self.hot_used
    }

    /// Pushes standalone single-section code (such as static trampolines) into the cold arena (16-byte aligned).
    pub fn push_trampoline(&mut self, bytes: &[u8]) -> Option<*const u8> {
        let align_used = (self.cold_used + 15) & !15;
        let cold_cap = self.total_size - self.hot_cap;
        if align_used + bytes.len() > cold_cap {
            return None;
        }
        // SAFETY: bounds checked above against `total_size`.
        let dst = unsafe { self.base.add(self.hot_cap + align_used) };
        // SAFETY: `dst` is writable RWX memory of at least `bytes.len()` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
        }
        self.cold_used = align_used + bytes.len();
        self.trampolines_end = self.cold_used;
        Some(dst.cast_const())
    }

    /// Resets all compiled blocks while keeping static trampolines intact.
    pub fn reset_blocks(&mut self) {
        self.hot_used = 0;
        self.cold_used = self.trampolines_end;
    }

    /// Commits a split hot/cold `Asm` block, resolving all cross-arena `rel32` fixups and returning the hot entry pointer
    /// and any patchable direct-chain links.
    pub fn commit(&mut self, asm: &mut Asm) -> Option<(*const u8, Vec<ResolvedLink>)> {
        let hot_off = (self.hot_used + 3) & !3;
        let cold_off = (self.cold_used + 3) & !3;
        let cold_cap = self.total_size - self.hot_cap;
        if hot_off + asm.hot.len() > self.hot_cap || cold_off + asm.cold.len() > cold_cap {
            return None;
        }
        let hot_base_addr = (self.base as usize) + hot_off;
        let cold_base_addr = (self.base as usize) + self.hot_cap + cold_off;

        for f in &asm.fixups {
            let (target_cold, target_off) = asm.labels[f.label.0].expect("unbound x64 label");
            let from_addr =
                if f.from_cold { cold_base_addr + f.offset } else { hot_base_addr + f.offset };
            let target_addr =
                if target_cold { cold_base_addr + target_off } else { hot_base_addr + target_off };
            let rel = (target_addr as isize - (from_addr as isize + 4)) as i32;
            let slice = if f.from_cold { &mut asm.cold } else { &mut asm.hot };
            slice[f.offset..f.offset + 4].copy_from_slice(&rel.to_le_bytes());
        }

        let mut resolved = Vec::with_capacity(asm.links.len());
        for link in &asm.links {
            let (miss_cold, miss_off) = asm.labels[link.miss_label.0].expect("unbound miss label");
            let miss_addr =
                if miss_cold { cold_base_addr + miss_off } else { hot_base_addr + miss_off };
            resolved.push(ResolvedLink {
                patch_site: (hot_base_addr + link.hot_offset) as *mut u8,
                target_key: link.target_key,
                miss_target: miss_addr as *const u8,
            });
        }

        // SAFETY: bounds checked above; `hot_dst` and `cold_dst` are disjoint regions within `self.base..+total_size`.
        unsafe {
            let hot_dst = self.base.add(hot_off);
            std::ptr::copy_nonoverlapping(asm.hot.as_ptr(), hot_dst, asm.hot.len());
            if !asm.cold.is_empty() {
                let cold_dst = self.base.add(self.hot_cap + cold_off);
                std::ptr::copy_nonoverlapping(asm.cold.as_ptr(), cold_dst, asm.cold.len());
            }
        }
        self.hot_used = hot_off + asm.hot.len();
        self.cold_used = cold_off + asm.cold.len();
        Some((hot_base_addr as *const u8, resolved))
    }
}

/// Patches a 4-byte `rel32` displacement at `patch_site` (inside an `E9 rel32` instruction) to jump directly to `target`.
///
/// # Safety
/// `patch_site` must point to a writable 4-byte `rel32` field inside a live `DualCodeHeap` within +/- 2 GiB of `target`.
#[inline]
pub unsafe fn patch_rel32(patch_site: *mut u8, target: *const u8) {
    let rel = (target as isize - (patch_site as isize + 4)) as i32;
    // SAFETY: `patch_site` is valid writable 4-byte `rel32` slot in `DualCodeHeap`.
    unsafe {
        std::ptr::write_unaligned(patch_site.cast::<i32>(), rel);
    }
}

impl Drop for DualCodeHeap {
    fn drop(&mut self) {
        // SAFETY: `self.base` and `self.total_size` came from `libc::mmap` in `DualCodeHeap::new`.
        unsafe {
            libc::munmap(self.base.cast::<libc::c_void>(), self.total_size);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assembler_encodes_alu_shifts_branches_and_memory_correctly() {
        let mut mem = DualCodeHeap::new(16384).expect("code memory");
        let mut a = Asm::new();
        // extern "C" fn(a: u64, b: u64, arr: *mut u64) -> u64
        // Computes: arr[2] = (a + b) ^ (a >> 3); return (a < b) ? arr[2] : (arr[2] as i32 as i64 as u64)
        let l_else = a.label();
        let l_done = a.label();
        a.mov64_rr(Reg::Rax, Reg::Rdi);
        a.add64_rr(Reg::Rax, Reg::Rsi);
        a.mov64_rr(Reg::Rcx, Reg::Rdi);
        a.shr64_imm(Reg::Rcx, 3);
        a.xor64_rr(Reg::Rax, Reg::Rcx);
        a.mov32_ri(Reg::R8, 2);
        a.mov64_mr_idx(Reg::Rdx, Reg::R8, 8, 0, Reg::Rax);
        a.cmp64_rr(Reg::Rdi, Reg::Rsi);
        a.jcc(Cc::AE, l_else);
        a.mov64_rm_idx(Reg::Rax, Reg::Rdx, Reg::R8, 8, 0);
        a.jmp(l_done);
        a.bind(l_else);
        a.movsxd_rm_idx(Reg::Rax, Reg::Rdx, Reg::R8, 8, 0);
        a.bind(l_done);
        a.ret();

        let code = mem.push_trampoline(a.finish()).expect("push");
        // SAFETY: `code` is a valid SysV x86_64 function matching the signature below.
        let func: unsafe extern "C" fn(u64, u64, *mut u64) -> u64 =
            unsafe { std::mem::transmute(code) };

        let mut arr = [0u64; 4];
        // SAFETY: `arr` has 4 valid elements.
        let r1 = unsafe { func(0x8000_0000, 0x9000_0000, arr.as_mut_ptr()) };
        let exp1 = 0x8000_0000u64.wrapping_add(0x9000_0000) ^ (0x8000_0000u64 >> 3);
        assert_eq!(arr[2], exp1);
        assert_eq!(r1, exp1);

        // SAFETY: `arr` has 4 valid elements and `func` matches the SysV x86_64 signature.
        let r2 = unsafe { func(0x9000_0000, 0x1000_0000, arr.as_mut_ptr()) };
        let exp2 = 0x9000_0000u64.wrapping_add(0x1000_0000) ^ (0x9000_0000u64 >> 3);
        assert_eq!(arr[2], exp2);
        assert_eq!(r2, (exp2 as i32) as i64 as u64);
    }

    #[test]
    fn assembler_encodes_bswap_bt_bts_and_sse2_correctly() {
        let mut mem = DualCodeHeap::new(16384).expect("code memory");
        let mut a = Asm::new();
        // extern "C" fn(bits: *mut u64, fp: *mut f32, val: u64) -> u64
        // Sets bit 75 in `bits`, tests bit 75 (adds 1 to return), computes fp[2] = fp[0] * fp[1] + fp[0],
        // returns bswap32(val as u32) | (bit_was_set << 32).
        a.mov32_ri(Reg::Rcx, 75);
        a.bts32_mr(Reg::Rdi, 0, Reg::Rcx);
        a.bt32_mr(Reg::Rdi, 0, Reg::Rcx);
        a.setcc(Cc::B, Reg::R8); // CF == 1 -> Cc::B!
        a.movzx64_r8(Reg::R8, Reg::R8);

        a.movss_xm(0, Reg::Rsi, 0);
        a.mulss_xm(0, Reg::Rsi, 4);
        a.addss_xm(0, Reg::Rsi, 0);
        a.movss_mx(Reg::Rsi, 8, 0);

        a.mov32_rr(Reg::Rax, Reg::Rdx);
        a.bswap32(Reg::Rax);
        a.shl64_imm(Reg::R8, 32);
        a.or64_rr(Reg::Rax, Reg::R8);
        // Also test `bt64_rr` on high bit 40 (`1 << 40`) -> sets bit 33 of return value.
        a.mov64_ri(Reg::R9, 1u64 << 40);
        a.mov32_ri(Reg::Rcx, 40);
        a.bt64_rr(Reg::R9, Reg::Rcx);
        a.setcc(Cc::B, Reg::R8);
        a.movzx64_r8(Reg::R8, Reg::R8);
        a.shl64_imm(Reg::R8, 33);
        a.or64_rr(Reg::Rax, Reg::R8);
        a.ret();

        let code = mem.push_trampoline(a.finish()).expect("push");
        // SAFETY: `code` is a valid SysV x86_64 function matching the signature below.
        let func: unsafe extern "C" fn(*mut u64, *mut f32, u64) -> u64 =
            unsafe { std::mem::transmute(code) };

        let mut bits = [0u64; 4];
        let mut fp = [3.5f32, 2.0f32, 0.0f32];
        // SAFETY: valid pointers.
        let out = unsafe { func(bits.as_mut_ptr(), fp.as_mut_ptr(), 0x1234_5678) };
        assert_eq!(bits[1], 1u64 << (75 - 64));
        assert!((fp[2] - 10.5).abs() < 1e-6);
        assert_eq!(out, (3u64 << 32) | 0x7856_3412);
    }
}
