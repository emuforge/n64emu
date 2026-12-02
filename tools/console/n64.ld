/* Our measurement programs, as one ELF file that libdragon's IPL3 loads.
 *
 * libdragon's boot/README.md (preview f26e1c16145e) says that its IPL3 loads every PT_LOAD segment of an ELF file
 * that follows it in the ROM (256-byte aligned), at the segment's virtual address, which has to be 8-byte aligned,
 * and that no segment may load into the last 64 KiB of RDRAM. So there is one PT_LOAD segment, at 80000400h
 * (above the processor's exception vectors), and memory that the program clears itself is NOLOAD.
 */
OUTPUT_FORMAT("elf32-tradbigmips")
OUTPUT_ARCH(mips)
ENTRY(_start)

PHDRS { image PT_LOAD; }

SECTIONS
{
    . = 0x80000400;
    .text : { *(.text.start) *(.text .text.*) } :image
    .rodata : { *(.rodata .rodata.*) } :image
    .data : { *(.data .data.*) *(.sdata .sdata.*) } :image
    . = ALIGN(16);
    __bss_start = .;
    .bss (NOLOAD) : { *(.sbss .sbss.*) *(.bss .bss.*) *(COMMON) } :image
    . = ALIGN(16);
    __bss_end = .;
    /* Memory that is only ever written through KSEG1 (uncached), and is never cleared through the cache. A cached
       write there would leave dirty lines that can later overwrite what was written uncached. */
    . = ALIGN(64);
    .uncached (NOLOAD) : { *(.uncached .uncached.*) } :image
    . = ALIGN(16);
    __stack_bottom = .;
    . += 0x4000;
    __stack_top = .;
    /DISCARD/ : { *(.MIPS.abiflags) *(.reginfo) *(.comment) *(.pdr) *(.gnu.attributes) }
}
