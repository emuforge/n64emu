// The entry point of our measurement programs, which libdragon's IPL3 calls.
// 
// THIS PROGRAM NEVER READS, SAVES, PRINTS OR SHOWS THE PIF'S ROM, IMEM (04001000h-04001FFFh), PIF RAM, or anything
// else of the console maker's. It only uses our own memory, the registers that it names, and the first 16 bytes
// of DMEM, which libdragon's IPL3 fills with its own boot flags.
// 
// libdragon's boot/README.md says that $sp points to the end of RDRAM at entry; we use our own stack instead, so
// that the program does not depend on how much memory there is.

    .section .text.start, "ax"
    .set noreorder
    .set noat
    .globl _start
_start:
    la      $sp, __stack_top
    addiu   $sp, $sp, -16
    // Interrupts off (Status.IE = 0), and the FPU usable (Status.CU1 = 1, bit 29) so that CFC1 can read FCR0
    mfc0    $t0, $12
    li      $t1, ~1
    and     $t0, $t0, $t1
    lui     $t1, 0x2000
    or      $t0, $t0, $t1
    mtc0    $t0, $12
    nop
    nop
    nop
    // Clear .bss (cached stores; nothing there is also used uncached)
    la      $t0, __bss_start
    la      $t1, __bss_end
1:  beq     $t0, $t1, 2f
    nop
    sw      $zero, 0($t0)
    b       1b
    addiu   $t0, $t0, 4
2:  jal     main
    nop
3:  b       3b
    nop
