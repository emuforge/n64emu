// Assembly for measurement program 3: timed loops of accesses to our own memory.
//
// THIS PROGRAM NEVER READS, SAVES, PRINTS OR SHOWS THE PIF'S ROM, PIF RAM, IMEM or anything else of the console
// maker's (see m3.c). It never touches 1FC00000h-1FCFFFFFh, and installs no TLB entry.
//
// Each loop is (address, count, step, uncached) -> Count ticks. It reads Count, makes `count` accesses, then loads one
// word from `uncached`, uses it and reads Count again. The load comes after everything in the write buffer, so writes are timed to
// their end. It costs the same for each count, as the loop's start does. The caller runs a loop once with a count of 1 before, so that it is in the
// instruction cache. The CACHE operations are from NEC's VR4300 manual, as known from training.

    .text
    .set noreorder
    .set noat

    .macro TIMED name, insn:vararg
    .globl \name
    .balign 32
\name:
    mfc0    $t0, $9
1:  \insn
    addiu   $a1, $a1, -1
    bne     $a1, $zero, 1b
    addu    $a0, $a0, $a2
    lw      $t1, 0($a3)
    addu    $t2, $t1, $zero
    mfc0    $t3, $9
    jr      $ra
    subu    $v0, $t3, $t0
    .endm

    TIMED m3_loads, lw $t4, 0($a0)
    TIMED m3_stores, sw $zero, 0($a0)
    TIMED m3_write_backs, cache 0x19, 0($a0)     // Hit_Write_Back, data cache
    TIMED m3_doubles, sd $zero, 0($a0)

// The same with `sd` and a number of NOPs after each
    .macro GAP nops
    .globl m3_gap_\nops
    .balign 32
m3_gap_\nops:
    mfc0    $t0, $9
1:  sd      $zero, 0($a0)
    .rept \nops
    nop
    .endr
    addiu   $a1, $a1, -1
    bne     $a1, $zero, 1b
    addu    $a0, $a0, $a2
    lw      $t1, 0($a3)
    addu    $t2, $t1, $zero
    mfc0    $t3, $9
    jr      $ra
    subu    $v0, $t3, $t0
    .endm
    GAP 0
    GAP 4
    GAP 8
    GAP 12
    GAP 16
    GAP 24
    GAP 32
    GAP 48

// void m3_data_cache_empty(void): Index_Write_Back_Invalidate on all 512 lines of the data cache
    .globl m3_data_cache_empty
    .balign 32
m3_data_cache_empty:
    lui     $t0, 0x8000
    ori     $t1, $t0, 0x2000
1:  cache   0x01, 0($t0)
    addiu   $t0, $t0, 16
    bne     $t0, $t1, 1b
    nop
    jr      $ra
    nop
