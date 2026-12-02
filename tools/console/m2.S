// Assembly for measurement program 2: sequences whose order of instructions matters.
//
// THIS PROGRAM NEVER READS, SAVES, PRINTS OR SHOWS THE PIF'S ROM, PIF RAM, IMEM or anything else of the console
// maker's (see m2.c). It never touches 1FC00000h-1FCFFFFFh, and installs no TLB entry.
//
// Register and bit numbers of the processor (Status, Cause, Count, Compare, EPC, FCR31, CACHE operations) are from
// NEC's VR4300 manual as the agent knows it from training; that manual was not opened for this program.

    .text
    .set noreorder
    .set noat

// --- Status and the exception handler ----------------------------------------------------------------------------

// u32 m2_status_setup(void): clears BEV (bit 22, so that exceptions go to 80000180h in our RDRAM and never to the
// boot ROM's vector), ERL, EXL and IE, sets CU1, and returns the Status that was there before.
    .globl m2_status_setup
m2_status_setup:
    mfc0    $v0, $12
    lui     $t1, 0xFFBF          // ~(1 << 22) in the upper half
    ori     $t1, $t1, 0xFFF8     // ~(ERL | EXL | IE)
    and     $t0, $v0, $t1
    lui     $t1, 0x2000          // CU1
    or      $t0, $t0, $t1
    mtc0    $t0, $12
    nop
    nop
    jr      $ra
    nop

// u32 m2_status(void)
    .globl m2_status
m2_status:
    mfc0    $v0, $12
    jr      $ra
    nop

// The handler for every exception (vector 80000180h jumps here). It counts the exception, keeps Cause, EPC and
// FCR31, clears FCR31's Cause field (so that the next FPU instruction does not trap again), and returns to the
// instruction after the one that caused it. The measured instructions are never in a branch delay slot.
    .globl m2_trap
    .balign 32
m2_trap:
    la      $k0, m2_trap_log
    lw      $k1, 0($k0)
    addiu   $k1, $k1, 1
    sw      $k1, 0($k0)
    mfc0    $k1, $13
    sw      $k1, 4($k0)
    mfc0    $k1, $14
    sw      $k1, 8($k0)
    .set push
    .set hardfloat
    cfc1    $k1, $31
    sw      $k1, 12($k0)
    lui     $k0, 0xFFFC
    ori     $k0, $k0, 0x0FFF     // ~(Cause field, bits 17-12)
    and     $k1, $k1, $k0
    ctc1    $k1, $31
    .set pop
    mfc0    $k0, $14
    addiu   $k0, $k0, 4
    mtc0    $k0, $14
    nop
    nop
    eret

// void m2_syscall(void): one SYSCALL, to check that the handler works before anything needs it
    .globl m2_syscall
m2_syscall:
    syscall
    jr      $ra
    nop

// void m2_dline_discard(void *kseg0): Hit_Invalidate on the data cache line (11h): drops it without writing it back
    .globl m2_dline_discard
m2_dline_discard:
    cache   0x11, 0($a0)
    jr      $ra
    nop

// void m2_iline_discard(void *kseg0): Hit_Invalidate on the instruction cache line (10h)
    .globl m2_iline_discard
m2_iline_discard:
    cache   0x10, 0($a0)
    jr      $ra
    nop

// void m2_iline_fill(void *kseg0): Fill on the instruction cache line (14h): loads it from memory without running it
    .globl m2_iline_fill
m2_iline_fill:
    cache   0x14, 0($a0)
    jr      $ra
    nop

// --- Group 1: a CACHE operation on a clean or a dirty line -------------------------------------------------------
//
// m2_cache_OP(u32 *kseg0, u32 *kseg1, u32 dirty, u32 out[4]); the two pointers are the same memory.
//   memory = A (uncached); load the line (now valid and clean, holding A); if dirty: store C through the cache;
//   memory = B (uncached), read back; the CACHE operation; then out = {what the load of the line gave, memory
//   before the operation, memory after it, a cached read after it}. A = A1A1A1A1h, B = B2B2B2B2h, C = C3C3C3C3h.
// No other memory access happens between the load of the line and the operation.
    .macro CACHE_CASE name, op
    .globl \name
    .balign 32
\name:
    lui     $t0, 0xA1A1
    ori     $t0, $t0, 0xA1A1
    sw      $t0, 0($a1)
    lw      $t1, 0($a1)
    lw      $t1, 0($a0)
    addu    $t1, $t1, $zero
    beq     $a2, $zero, 1f
    lui     $t0, 0xC3C3
    ori     $t0, $t0, 0xC3C3
    sw      $t0, 0($a0)
1:  lui     $t0, 0xB2B2
    ori     $t0, $t0, 0xB2B2
    sw      $t0, 0($a1)
    lw      $t2, 0($a1)
    addu    $t2, $t2, $zero
    cache   \op, 0($a0)
    lw      $t3, 0($a1)
    lw      $t4, 0($a0)
    sw      $t1, 0($a3)
    sw      $t2, 4($a3)
    sw      $t3, 8($a3)
    jr      $ra
    sw      $t4, 12($a3)
    .endm

    CACHE_CASE m2_cache_iwbi, 0x01   // Index_Write_Back_Invalidate, data cache
    CACHE_CASE m2_cache_hwbi, 0x15   // Hit_Write_Back_Invalidate, data cache
    CACHE_CASE m2_cache_hwb, 0x19    // Hit_Write_Back, data cache
    CACHE_CASE m2_cache_hinv, 0x11   // Hit_Invalidate, data cache

// --- Group 7: Count and Compare ------------------------------------------------------------------------------------

// u32 m2_count_after_K(void): writes 0 to Count, waits K NOPs, and returns Count
    .macro COUNT_AFTER k
    .globl m2_count_after_\k
    .balign 32
m2_count_after_\k:
    mtc0    $zero, $9
    .rept \k
    nop
    .endr
    mfc0    $v0, $9
    jr      $ra
    nop
    .endm
    COUNT_AFTER 0
    COUNT_AFTER 1
    COUNT_AFTER 2
    COUNT_AFTER 3
    COUNT_AFTER 4
    COUNT_AFTER 5
    COUNT_AFTER 6
    COUNT_AFTER 7

    .macro WAIT16
    .rept 16
    nop
    .endr
    .endm

// u32 m2_ip7_count_equal(u32 c): Compare = c, then Count = c; returns Cause after 16 NOPs
    .globl m2_ip7_count_equal
    .balign 32
m2_ip7_count_equal:
    mtc0    $a0, $11
    nop
    mtc0    $a0, $9
    WAIT16
    mfc0    $v0, $13
    jr      $ra
    nop

// u32 m2_ip7_count_before(u32 c): Compare = c, then Count = c - 1; returns Cause after 16 NOPs
    .globl m2_ip7_count_before
    .balign 32
m2_ip7_count_before:
    mtc0    $a0, $11
    addiu   $t0, $a0, -1
    mtc0    $t0, $9
    WAIT16
    mfc0    $v0, $13
    jr      $ra
    nop

// u32 m2_ip7_count_after(u32 c): Compare = c, then Count = c + 1; returns Cause after 16 NOPs
    .globl m2_ip7_count_after
    .balign 32
m2_ip7_count_after:
    mtc0    $a0, $11
    addiu   $t0, $a0, 1
    mtc0    $t0, $9
    WAIT16
    mfc0    $v0, $13
    jr      $ra
    nop

// u32 m2_cause_write_zero(void): writes 0 to Cause, and returns Cause after 4 NOPs
    .globl m2_cause_write_zero
m2_cause_write_zero:
    mtc0    $zero, $13
    nop
    nop
    nop
    nop
    mfc0    $v0, $13
    jr      $ra
    nop

// u32 m2_compare_rewrite(void): writes Compare with its own value, and returns Cause after 4 NOPs
    .globl m2_compare_rewrite
m2_compare_rewrite:
    mfc0    $t0, $11
    nop
    mtc0    $t0, $11
    nop
    nop
    nop
    nop
    mfc0    $v0, $13
    jr      $ra
    nop

// u32 m2_compare_far(void): Compare = Count + 2^30 (clears IP7, and no match comes for 46 s); returns Cause
    .globl m2_compare_far
m2_compare_far:
    mfc0    $t0, $9
    lui     $t1, 0x4000
    addu    $t0, $t0, $t1
    mtc0    $t0, $11
    nop
    nop
    mfc0    $v0, $13
    jr      $ra
    nop

// --- Group 2: floating point ---------------------------------------------------------------------------------------
//
// void m2_fpu_NAME(struct fpu_case *c): c holds (in bytes) 0: operand fs (64 bits), 8: operand ft, 16: what is in the
// result register before (a marker), 24: FCR31 before, 32: the result's bits (written), 40: FCR31 after (written).
// Only even FPU registers are used, and S values are moved with LWC1/SWC1, D values with LDC1/SDC1, so it works with
// Status.FR 0 or 1. S operands are the first word of their 8 bytes.

    .macro FPU_S name, insn
    .globl \name
    .balign 32
\name:
    .set push
    .set hardfloat
    lw      $t0, 24($a0)
    ctc1    $t0, $31
    lwc1    $f0, 0($a0)
    lwc1    $f2, 8($a0)
    lwc1    $f4, 16($a0)
    nop
    \insn
    nop
    swc1    $f4, 32($a0)
    cfc1    $t0, $31
    sw      $t0, 40($a0)
    jr      $ra
    nop
    .set pop
    .endm

    .macro FPU_D name, insn
    .globl \name
    .balign 32
\name:
    .set push
    .set hardfloat
    lw      $t0, 24($a0)
    ctc1    $t0, $31
    ldc1    $f0, 0($a0)
    ldc1    $f2, 8($a0)
    ldc1    $f4, 16($a0)
    nop
    \insn
    nop
    sdc1    $f4, 32($a0)
    cfc1    $t0, $31
    sw      $t0, 40($a0)
    jr      $ra
    nop
    .set pop
    .endm

    FPU_S m2_fpu_div_s, "div.s $f4, $f0, $f2"
    FPU_D m2_fpu_div_d, "div.d $f4, $f0, $f2"
    FPU_S m2_fpu_cvt_w_s, "cvt.w.s $f4, $f0"
    FPU_S m2_fpu_abs_s, "abs.s $f4, $f0"
    FPU_S m2_fpu_neg_s, "neg.s $f4, $f0"
    FPU_S m2_fpu_c_eq_s, "c.eq.s $f0, $f2"
    FPU_D m2_fpu_cvt_l_d, "cvt.l.d $f4, $f0"
    FPU_S m2_fpu_mul_s, "mul.s $f4, $f0, $f2"
    FPU_S m2_fpu_sqrt_s, "sqrt.s $f4, $f0"

// D operand, S result: cvt.s.d reads $f0 as D. The FPU_S macro loads $f0 with LWC1, so this one loads it as D.
    .globl m2_fpu_cvt_s_d_from_d
    .balign 32
m2_fpu_cvt_s_d_from_d:
    .set push
    .set hardfloat
    lw      $t0, 24($a0)
    ctc1    $t0, $31
    ldc1    $f0, 0($a0)
    lwc1    $f4, 16($a0)
    nop
    cvt.s.d $f4, $f0
    nop
    swc1    $f4, 32($a0)
    cfc1    $t0, $31
    sw      $t0, 40($a0)
    jr      $ra
    nop
    .set pop

// S operand, D result: cvt.d.s reads $f0 as S, so it is loaded with LWC1.
    .globl m2_fpu_cvt_d_s_from_s
    .balign 32
m2_fpu_cvt_d_s_from_s:
    .set push
    .set hardfloat
    lw      $t0, 24($a0)
    ctc1    $t0, $31
    lwc1    $f0, 0($a0)
    ldc1    $f4, 16($a0)
    nop
    cvt.d.s $f4, $f0
    nop
    sdc1    $f4, 32($a0)
    cfc1    $t0, $31
    sw      $t0, 40($a0)
    jr      $ra
    nop
    .set pop

// --- Group 4: the ninth bits, read in MI's EBus mode -------------------------------------------------------------
//
// void m2_ebus_read(u32 *kseg1, u32 out[4]): sets EBus mode (MI_MODE write bit 10), reads MI_MODE back, reads the
// two words at the address uncached, clears EBus mode (write bit 9), reads MI_MODE back, and only then writes out
// {word 0, word 1, MI_MODE while set, MI_MODE after clearing}. n64brew's MIPS Interface page: the mode changes
// every CPU access to RDRAM, so nothing between setting and clearing it touches RDRAM but the two reads: the
// caller loads the sequence's two cache lines with m2_iline_fill first, out is in the data cache already (the
// caller writes it first), and interrupts are off. It is 92 bytes from a 32-byte boundary: three cache lines.
// If EBus mode never clears, it waits for ever: that is why group 4 is one of the last.
    .globl m2_ebus_read
    .balign 32
m2_ebus_read:
    lui     $t9, 0xA430
    ori     $t8, $zero, 0x400
    sw      $t8, 0($t9)          // MI_MODE: set EBus mode
    ori     $t5, $zero, 64
1:  lw      $t7, 0($t9)          // wait until MI_MODE says EBus (bit 8), at most 64 reads
    andi    $t4, $t7, 0x100
    bne     $t4, $zero, 2f
    addiu   $t5, $t5, -1
    bne     $t5, $zero, 1b
    nop
2:  lw      $t0, 0($a0)
    lw      $t1, 4($a0)
    ori     $t8, $zero, 0x200
    sw      $t8, 0($t9)          // MI_MODE: clear EBus mode
3:  lw      $t6, 0($t9)          // wait until it is clear: no instruction may come from RDRAM before
    andi    $t4, $t6, 0x100
    bne     $t4, $zero, 3b
    nop
    sw      $t0, 0($a1)
    sw      $t1, 4($a1)
    sw      $t7, 8($a1)
    jr      $ra
    sw      $t6, 12($a1)

// void m2_sd(u32 *kseg1, u32 high, u32 low): one 64-bit uncached store of high:low
    .globl m2_sd
m2_sd:
    dsll32  $t0, $a1, 0
    dsll32  $t1, $a2, 0
    dsrl32  $t1, $t1, 0
    or      $t0, $t0, $t1
    sd      $t0, 0($a0)
    jr      $ra
    nop

// void m2_ld(u32 *kseg1, u32 out[2]): one 64-bit uncached load, written to out as high, low
    .globl m2_ld
m2_ld:
    ld      $t0, 0($a0)
    dsrl32  $t1, $t0, 0
    sw      $t1, 0($a1)
    jr      $ra
    sw      $t0, 4($a1)
