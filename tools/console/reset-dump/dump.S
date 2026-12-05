// Our own boot code for a console measurement: what is in RDRAM after a game ran and reset was pressed.
//
// It runs where the PIF's boot program puts a cartridge's boot code (DMEM, A4000040h): build.sh makes it a ROM's boot
// code, and it has to be signed for the chip that started the console before it runs there. It never reads IMEM, the PIF's ROM or PIF RAM; it writes only the PIF RAM
// command byte that ends the boot (n64brew's PIF-NUS page). The CPU never reads RDRAM: the PI copies it to the
// SummerCart64's SDRAM, which the computer reads with `sc64deployer dump`.
//
// SummerCart64 facts from its docs/01_memory_map.md, 02_n64_commands.md and 04_config_options.md (v2.20.2):
// registers at PI 1FFF0000h after the KEY sequence, command 'C' (CONFIG_SET) with config 1 (ROM_WRITE_ENABLE),
// and ROM space at PI 10000000h mapped to SDRAM 0.
//
// What the SDRAM holds afterwards (SDRAM addresses, which are PI addresses less 10000000h):
//   03000000h  marker: 'STRT' once the registers are saved, 'DMP1' after the first copy, 'DONE' at the end
//   03000100h  the saved words (below), 64 of them
//   02000000h  8 MiB of RDRAM as it was, before anything touched the data cache
//   02800000h  8 MiB of RDRAM after every line of the data cache was written back (Index_Writeback_Invalidate_D)
//
// Saved words (index: what): 0 a marker 'REGS', 1-31 GPRs 1-31 at entry (26 is lost: it holds the base),
// 32 Status, 33 Cause, 34 EPC, 35 ErrorEPC, 36 Config, 37 Count, 38-41 MI 0-0Ch, 42 SP_STATUS,
// 43-50 RI 0-1Ch, 51 SI_STATUS, 52-55 PI 0-0Ch, 56 PI_STATUS.

    .set noreorder
    .set noat
    .text
    .globl _start

#define SAVE 0x0E00          /* in DMEM, after our code and before the words that the signer changes */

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

    .macro save_reg n
    sw      $\n, (SAVE + 4 * \n)($k0)
    .endm

_start:
    lui     $k0, 0xA400
    save_reg 1
    save_reg 2
    save_reg 3
    save_reg 4
    save_reg 5
    save_reg 6
    save_reg 7
    save_reg 8
    save_reg 9
    save_reg 10
    save_reg 11
    save_reg 12
    save_reg 13
    save_reg 14
    save_reg 15
    save_reg 16
    save_reg 17
    save_reg 18
    save_reg 19
    save_reg 20
    save_reg 21
    save_reg 22
    save_reg 23
    save_reg 24
    save_reg 25
    save_reg 27
    save_reg 28
    save_reg 29
    save_reg 30
    save_reg 31
    li      $t0, 0x52454753          /* 'REGS' */
    sw      $t0, SAVE($k0)
    mfc0    $t0, $12
    sw      $t0, (SAVE + 4 * 32)($k0)
    mfc0    $t0, $13
    sw      $t0, (SAVE + 4 * 33)($k0)
    mfc0    $t0, $14
    sw      $t0, (SAVE + 4 * 34)($k0)
    mfc0    $t0, $30
    sw      $t0, (SAVE + 4 * 35)($k0)
    mfc0    $t0, $16
    sw      $t0, (SAVE + 4 * 36)($k0)
    mfc0    $t0, $9
    sw      $t0, (SAVE + 4 * 37)($k0)

    /* End the boot, so that the PIF does not stop the processor while the copies run. */
    lui     $t0, 0xBFC0
    li      $t1, 8
    sw      $t1, 0x07FC($t0)

    /* Registers of the RCP: MI 0-0Ch, SP_STATUS, RI 0-1Ch, SI_STATUS, PI 0-0Ch and PI_STATUS. */
    lui     $t0, 0xA430
    lw      $t1, 0x00($t0)
    sw      $t1, (SAVE + 4 * 38)($k0)
    lw      $t1, 0x04($t0)
    sw      $t1, (SAVE + 4 * 39)($k0)
    lw      $t1, 0x08($t0)
    sw      $t1, (SAVE + 4 * 40)($k0)
    lw      $t1, 0x0C($t0)
    sw      $t1, (SAVE + 4 * 41)($k0)
    lui     $t0, 0xA404
    lw      $t1, 0x10($t0)
    sw      $t1, (SAVE + 4 * 42)($k0)
    lui     $t0, 0xA470
    addiu   $t2, $k0, (SAVE + 4 * 43)
    li      $t3, 8
1:  lw      $t1, 0($t0)
    sw      $t1, 0($t2)
    addiu   $t0, $t0, 4
    addiu   $t3, $t3, -1
    bnez    $t3, 1b
    addiu   $t2, $t2, 4
    lui     $t0, 0xA480
    lw      $t1, 0x18($t0)
    sw      $t1, (SAVE + 4 * 51)($k0)
    lui     $t0, 0xA460
    lw      $t1, 0x00($t0)
    sw      $t1, (SAVE + 4 * 52)($k0)
    lw      $t1, 0x04($t0)
    sw      $t1, (SAVE + 4 * 53)($k0)
    lw      $t1, 0x08($t0)
    sw      $t1, (SAVE + 4 * 54)($k0)
    lw      $t1, 0x0C($t0)
    sw      $t1, (SAVE + 4 * 55)($k0)
    lw      $t1, 0x10($t0)
    sw      $t1, (SAVE + 4 * 56)($k0)

    /* Unlock the SummerCart64's registers, and let the PI write its ROM space (SDRAM). */
    pi_store 0xBFFF0010, 0
    pi_store 0xBFFF0010, 0x5F554E4C
    pi_store 0xBFFF0010, 0x4F434B5F
    pi_store 0xBFFF0004, 1
    pi_store 0xBFFF0008, 1
    pi_store 0xBFFF0000, 0x43       /* 'C' */
    li      $t3, 0x100000           /* give up waiting after this many reads */
2:  pi_wait
    lui     $t0, 0xBFFF
    lw      $t1, 0($t0)
    bgez    $t1, 3f                 /* CMD_BUSY is bit 31 */
    addiu   $t3, $t3, -1
    bnez    $t3, 2b
    nop
3:
    /* The saved words, to SDRAM 03000100h. */
    addiu   $t2, $k0, SAVE
    li      $t4, 0xB3000100
    li      $t3, 64
4:  pi_wait
    lw      $t1, 0($t2)
    sw      $t1, 0($t4)
    addiu   $t2, $t2, 4
    addiu   $t3, $t3, -1
    bnez    $t3, 4b
    addiu   $t4, $t4, 4
    pi_store 0xB3000000, 0x53545254 /* 'STRT' */

    /* RDRAM as it was, to SDRAM 02000000h, 1 MiB at a time. */
    li      $t5, 0x12000000
    bal     copy_rdram
    nop
    pi_store 0xB3000000, 0x444D5031 /* 'DMP1' */

    /* Write back every line of the data cache (8 KiB, 16-byte lines), then copy again to 02800000h. */
    lui     $t0, 0x8000
    li      $t3, 512
5:  cache   0x01, 0($t0)
    addiu   $t3, $t3, -1
    bnez    $t3, 5b
    addiu   $t0, $t0, 16
    li      $t5, 0x12800000
    bal     copy_rdram
    nop
    pi_store 0xB3000000, 0x444F4E45 /* 'DONE' */
6:  b       6b
    nop

/* Copies RDRAM 0-7FFFFFh to PI address $t5 with the PI's DMA (PI_RD_LEN: from RDRAM to the cartridge). */
copy_rdram:
    li      $t6, 0                  /* RDRAM address */
    li      $t7, 8
7:  pi_wait
    lui     $t8, 0xA460
    sw      $t6, 0x00($t8)          /* PI_DRAM_ADDR */
    sw      $t5, 0x04($t8)          /* PI_CART_ADDR */
    li      $t1, 0xFFFFF
    sw      $t1, 0x08($t8)          /* PI_RD_LEN: 1 MiB */
    pi_wait
    li      $t1, 0x100000
    addu    $t6, $t6, $t1
    addu    $t5, $t5, $t1
    addiu   $t7, $t7, -1
    bnez    $t7, 7b
    nop
    lui     $t8, 0xA460
    li      $t1, 2
    jr      $ra
    sw      $t1, 0x10($t8)          /* PI_STATUS: clear the PI's interrupt */
