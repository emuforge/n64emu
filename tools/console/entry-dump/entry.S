// Our own program for a console measurement: what a cartridge's boot code leaves when it starts the game.
//
// It is the game: it sits at ROM 1000h, after a cartridge's own header and boot code, and the boot code copies it to
// the header's entry address and jumps there (n64brew's ROM_Header and CIC-NUS). It is linked at 80000400h. It never
// reads IMEM, the PIF's ROM or PIF RAM; it writes only the PIF RAM command byte that ends the boot (n64brew's
// PIF-NUS). RDRAM is copied to the SummerCart64's SDRAM by the PI, as the reset dump does.
//
// What the SDRAM holds afterwards (SDRAM addresses, which are PI addresses less 10000000h):
//   03000000h  marker after a power-on: STRT, DMP1, DMP2, DMEM, then FILL (RDRAM filled; press reset). 03010000h after a reset: ... DONE
//   03000100h  the saved words (below), 64-bit each, big-endian
//   03002000h  DMEM, 4 KiB, through the RSP's DMA into RDRAM 00010000h, which is ours
//   02000000h  8 MiB of RDRAM as it was, before anything touched the data cache
//   02800000h  8 MiB of RDRAM after every line of the data cache was written back
// After a reset, the same at 03010100h (words), 03012000h (DMEM), 01000000h and 01800000h (RDRAM): what does not hold
// C0000000h + its address there was written by the boot after the reset.
//
// Saved doublewords, at RDRAM 00008000h (ours) and then in SDRAM 03000100h:
//   0 'ENTRY' marker, 1-31 GPRs at entry (26 is lost: it holds the base), 32 HI, 33 LO,
//   34-65 COP0 registers 0-31 (dmfc0; 7, 21-25 and 31 do not exist and read whatever they read),
//   66 FCR31 and 67-98 FPRs 0-31 (mfc1, 32 bits each, with Status as it is plus CU1),
//   99-226 the TLB: for entries 0-31, EntryHi, EntryLo0, EntryLo1, PageMask (after the COP0 registers were saved),
//   227- the RCP's registers, 32 bits each, in the order of the table `regs` below.
// SP_SEMAPHORE is read last of all, as reading it sets it.

    .module oddspreg
    .set noreorder
    .set noat
    .set mips3
    .text
    .globl _start

#define BUF   0xA0008000   /* uncached, so that saving does not touch the data cache */
#define DMEMBUF 0x00010000 /* physical, for the RSP's DMA */

    .macro pi_wait
    lui     $t8, 0xA460
1:  lw      $t9, 0x10($t8)
    andi    $t9, $t9, 3
    bnez    $t9, 1b
    nop
    .endm

    .macro pi_store address, value
    pi_wait
    li      $t0, \address
    li      $t1, \value
    sw      $t1, 0($t0)
    .endm

    .macro marker value
    pi_wait
    li      $t1, \value
    sw      $t1, 0($s0)
    .endm

    .macro save_gpr n
    sd      $\n, (8 * \n)($k0)
    .endm

    .macro save_cop0 n
    dmfc0   $t0, $\n
    sd      $t0, (8 * (34 + \n))($k0)
    .endm

_start:
    lui     $k0, 0xA000
    ori     $k0, $k0, 0x8000
    save_gpr 1
    save_gpr 2
    save_gpr 3
    save_gpr 4
    save_gpr 5
    save_gpr 6
    save_gpr 7
    save_gpr 8
    save_gpr 9
    save_gpr 10
    save_gpr 11
    save_gpr 12
    save_gpr 13
    save_gpr 14
    save_gpr 15
    save_gpr 16
    save_gpr 17
    save_gpr 18
    save_gpr 19
    save_gpr 20
    save_gpr 21
    save_gpr 22
    save_gpr 23
    save_gpr 24
    save_gpr 25
    save_gpr 27
    save_gpr 28
    save_gpr 29
    save_gpr 30
    save_gpr 31
    mfhi    $t0
    sd      $t0, (8 * 32)($k0)
    mflo    $t0
    sd      $t0, (8 * 33)($k0)
    save_cop0 0
    save_cop0 1
    save_cop0 2
    save_cop0 3
    save_cop0 4
    save_cop0 5
    save_cop0 6
    save_cop0 8
    save_cop0 9
    save_cop0 10
    save_cop0 11
    save_cop0 12
    save_cop0 13
    save_cop0 14
    save_cop0 15
    save_cop0 16
    save_cop0 17
    save_cop0 18
    save_cop0 19
    save_cop0 20
    save_cop0 26
    save_cop0 27
    save_cop0 28
    save_cop0 29
    save_cop0 30
    lui     $t0, 0x454E
    ori     $t0, $t0, 0x5452
    dsll32  $t0, $t0, 0
    lui     $t1, 0x5900
    or      $t0, $t0, $t1          /* 'ENTRY' and zeros */
    sd      $t0, 0($k0)

    /* End the boot, so that the PIF does not stop the processor while the copies run. */
    lui     $t0, 0xBFC0
    li      $t1, 8
    sw      $t1, 0x07FC($t0)

    /* The FPU: let the processor use it, with Status as it was otherwise. */
    mfc0    $t0, $12
    lui     $t1, 0x2000
    or      $t1, $t0, $t1
    mtc0    $t1, $12
    nop
    nop
    cfc1    $t2, $31
    sd      $t2, (8 * 66)($k0)
    .irp n, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26,27,28,29,30,31
    mfc1    $t2, $f\n
    sd      $t2, (8 * (67 + \n))($k0)
    .endr

    /* The TLB, after its COP0 registers were saved. */
    addiu   $t2, $k0, (8 * 99)
    li      $t3, 0
1:  mtc0    $t3, $0
    nop
    nop
    tlbr
    nop
    nop
    dmfc0   $t1, $10
    sd      $t1, 0($t2)
    dmfc0   $t1, $2
    sd      $t1, 8($t2)
    dmfc0   $t1, $3
    sd      $t1, 16($t2)
    dmfc0   $t1, $5
    sd      $t1, 24($t2)
    addiu   $t2, $t2, 32
    addiu   $t3, $t3, 1
    sltiu   $t1, $t3, 32
    bnez    $t1, 1b
    nop

    /* The RCP's registers, from the table, each into a doubleword. */
    addiu   $t2, $k0, (8 * 227)
    la      $t4, regs
2:  lw      $t5, 0($t4)            /* address */
    beqz    $t5, 4f
    lw      $t6, 4($t4)            /* how many words */
3:  lw      $t1, 0($t5)
    sd      $t1, 0($t2)
    addiu   $t2, $t2, 8
    addiu   $t5, $t5, 4
    addiu   $t6, $t6, -1
    bnez    $t6, 3b
    nop
    b       2b
    addiu   $t4, $t4, 8
4:  lui     $t0, 0xA404
    lw      $t1, 0x1C($t0)         /* SP_SEMAPHORE, last: reading it sets it */
    sd      $t1, 0($t2)
    addiu   $t2, $t2, 8
    li      $t1, -1
    sd      $t1, 0($t2)            /* the end of the words */

    /* Unlock the SummerCart64's registers, and let the PI write its ROM space (SDRAM). */
    pi_store 0xBFFF0010, 0
    pi_store 0xBFFF0010, 0x5F554E4C
    pi_store 0xBFFF0010, 0x4F434B5F
    pi_store 0xBFFF0004, 1
    pi_store 0xBFFF0008, 1
    pi_store 0xBFFF0000, 0x43       /* 'C' */
    li      $t3, 0x100000           /* give up waiting after this many reads */
5:  pi_wait
    lui     $t0, 0xBFFF
    lw      $t1, 0($t0)
    bgez    $t1, 6f                 /* CMD_BUSY is bit 31 */
    addiu   $t3, $t3, -1
    bnez    $t3, 5b
    nop
6:
    /* Where this boot's results go: a power-on's (s5 is 0) or a reset's (s5 is 1). */
    bnez    $s5, 12f
    nop
    li      $s0, 0xB3000000         /* marker */
    li      $s1, 0x13000000         /* words at +100h, DMEM at +2000h */
    b       13f
    li      $s2, 0x12000000         /* RDRAM at +0 and +800000h */
12: li      $s0, 0xB3010000
    li      $s1, 0x13010000
    li      $s2, 0x11000000         /* after our ROM image, which is 1 MiB and 4 KiB */
13:
    /* The saved words: 8 KiB is enough for them. */
    li      $t6, 0x00008000
    addiu   $t5, $s1, 0x100
    li      $t1, 0x1FFF
    jal     pi_copy
    nop
    marker  0x53545254              /* 'STRT' */

    /* RDRAM as it was. */
    move    $t5, $s2
    jal     copy_rdram
    nop
    marker  0x444D5031              /* 'DMP1' */

    /* Write back every line of the data cache (8 KiB, 16-byte lines), then copy again, 8 MiB further. */
    lui     $t0, 0x8000
    li      $t3, 512
7:  cache   0x01, 0($t0)
    addiu   $t3, $t3, -1
    bnez    $t3, 7b
    addiu   $t0, $t0, 16
    lui     $t5, 0x80
    addu    $t5, $t5, $s2
    jal     copy_rdram
    nop
    marker  0x444D5032              /* 'DMP2' */

    /* DMEM, through the RSP's DMA into RDRAM 00010000h (ours). */
    lui     $t0, 0xA404
8:  lw      $t1, 0x18($t0)         /* SP_DMA_BUSY */
    bnez    $t1, 8b
    nop
    sw      $zero, 0x00($t0)       /* SP_MEM_ADDR: DMEM 0 */
    li      $t1, DMEMBUF
    sw      $t1, 0x04($t0)         /* SP_DRAM_ADDR */
    li      $t1, 0xFFF
    sw      $t1, 0x0C($t0)         /* SP_WR_LEN: from DMEM to RDRAM, 4 KiB */
9:  lw      $t1, 0x18($t0)
    bnez    $t1, 9b
    nop
    li      $t6, DMEMBUF
    addiu   $t5, $s1, 0x2000
    li      $t1, 0xFFF
    jal     pi_copy
    nop
    marker  0x444D454D              /* 'DMEM' */
    bnez    $s5, 15f
    nop

    /* After a power-on: fill all of RDRAM but our own megabyte with C0000000h + its address, uncached, so that
       what the boot after a reset writes can be told from what was there. Then wait for the reset. */
    lui     $t0, 0xA000
    li      $t2, 0xC0000000
    14: sll     $t1, $t0, 3
    srl     $t1, $t1, 3
    or      $t1, $t1, $t2
    sw      $t1, 0($t0)
    addiu   $t0, $t0, 4
    li      $t9, 0xA0000400
    bne     $t0, $t9, 16f
    nop
    li      $t0, 0xA0100400          /* skip our own megabyte */
16: li      $t9, 0xA0800000
    bne     $t0, $t9, 14b
    nop
    marker  0x46494C4C              /* 'FILL': press reset now */
10: b       10b
    nop

15: marker  0x444F4E45              /* 'DONE' */
11: b       11b
    nop

/* Copies $t1 + 1 bytes from RDRAM $t6 to PI address $t5 with the PI's DMA (PI_RD_LEN). */
pi_copy:
    lui     $t8, 0xA460
1:  lw      $t9, 0x10($t8)
    andi    $t9, $t9, 3
    bnez    $t9, 1b
    nop
    sw      $t6, 0x00($t8)          /* PI_DRAM_ADDR */
    sw      $t5, 0x04($t8)          /* PI_CART_ADDR */
    sw      $t1, 0x08($t8)          /* PI_RD_LEN */
2:  lw      $t9, 0x10($t8)
    andi    $t9, $t9, 3
    bnez    $t9, 2b
    nop
    li      $t1, 2
    jr      $ra
    sw      $t1, 0x10($t8)          /* PI_STATUS: clear the PI's interrupt */

/* Copies RDRAM 0-7FFFFFh to PI address $t5, 1 MiB at a time. */
copy_rdram:
    move    $s7, $ra
    li      $t6, 0
    li      $s6, 8
11: li      $t1, 0xFFFFF
    jal     pi_copy
    nop
    li      $t1, 0x100000
    addu    $t6, $t6, $t1
    addu    $t5, $t5, $t1
    addiu   $s6, $s6, -1
    bnez    $s6, 11b
    nop
    jr      $s7
    nop

    .align 3
/* The RCP's registers that are read: address (uncached) and how many words. Not IMEM, DMEM or PIF RAM. */
regs:
    .word 0xA4300000, 4             /* MI */
    .word 0xA4040000, 7             /* SP: MEM_ADDR to DMA_BUSY (the semaphore comes last, apart) */
    .word 0xA4080000, 1             /* SP_PC */
    .word 0xA4100000, 8             /* DPC */
    .word 0xA4400000, 14            /* VI */
    .word 0xA4500000, 6             /* AI */
    .word 0xA4600000, 13            /* PI */
    .word 0xA4700000, 8             /* RI */
    .word 0xA4800000, 2             /* SI: DRAM_ADDR, PIF_AD_RD64B */
    .word 0xA4800010, 1             /* SI_PIF_AD_WR64B */
    .word 0xA4800018, 1             /* SI_STATUS */
    .word 0, 0
