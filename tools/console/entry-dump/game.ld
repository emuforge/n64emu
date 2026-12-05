OUTPUT_FORMAT("elf32-tradbigmips")
OUTPUT_ARCH(mips)
ENTRY(_start)
PHDRS { image PT_LOAD; }
SECTIONS
{
    . = 0x80000400;
    .text : { *(.text .text.*) } :image
    /DISCARD/ : { *(.MIPS.abiflags) *(.reginfo) *(.comment) *(.pdr) *(.gnu.attributes) *(.data) *(.bss) }
}
