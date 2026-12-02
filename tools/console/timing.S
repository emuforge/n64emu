// Timed sequences and processor registers for our measurement programs.
// 
// THIS PROGRAM NEVER READS, SAVES, PRINTS OR SHOWS THE PIF'S ROM, IMEM, PIF RAM or anything else of the console
// maker's (see start.S).
// 
// Count (CP0 register 9) is the clock: CONSOLE-LIST.md says that it ticks every 2 processor cycles. Each timed
// sequence reads Count, waits 0, 1 or 2 NOPs (the "phase"), loads one word, uses it (so that the processor has to
// wait for it), and reads Count again. The result is in Count ticks and includes the sequence's own fixed cost: a
// load that hits the data cache is timed the same way and is the baseline to subtract. The sequences start on a
// 32-byte boundary, so that each one fits in one instruction cache line (a guess about what matters: the lines are
// 32 bytes in NEC's VR4300 manual, which was not opened for this program).

    .text
    .set noreorder
    .set noat

// uint32_t time_load_0(volatile uint32_t *address)   and _1, _2 with 1 and 2 NOPs before the load
    .balign 32
    .globl time_load_0
time_load_0:
    mfc0    $t0, $9
    lw      $t1, 0($a0)
    addu    $t2, $t1, $zero
    mfc0    $t3, $9
    jr      $ra
    subu    $v0, $t3, $t0

    .balign 32
    .globl time_load_1
time_load_1:
    mfc0    $t0, $9
    nop
    lw      $t1, 0($a0)
    addu    $t2, $t1, $zero
    mfc0    $t3, $9
    jr      $ra
    subu    $v0, $t3, $t0

    .balign 32
    .globl time_load_2
time_load_2:
    mfc0    $t0, $9
    nop
    nop
    lw      $t1, 0($a0)
    addu    $t2, $t1, $zero
    mfc0    $t3, $9
    jr      $ra
    subu    $v0, $t3, $t0

// uint32_t read_count(void)
    .balign 8
    .globl read_count
read_count:
    mfc0    $v0, $9
    jr      $ra
    nop

// uint32_t read_prid(void): the processor's PRId (CP0 register 15)
    .globl read_prid
read_prid:
    mfc0    $v0, $15
    jr      $ra
    nop

// uint32_t read_fcr0(void): the FPU's implementation and revision register (FCR0). Status.CU1 is set in start.S.
    .globl read_fcr0
read_fcr0:
    .set push
    .set hardfloat
    cfc1    $v0, $0
    .set pop
    jr      $ra
    nop

// void data_line_out(void *address): Hit_Writeback_Invalidate on the data cache line of a KSEG0 address
// (CACHE operation 5 on the data cache, 0x15). The program only ever reads that line through the cache, so it is
// clean, nothing is written back, and the next load misses.
    .globl data_line_out
data_line_out:
    cache   0x15, 0($a0)
    jr      $ra
    nop
