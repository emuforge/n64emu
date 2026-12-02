/* What our measurement programs share: hardware access, the record that they report, the screen and the output.
 *
 * THESE PROGRAMS NEVER READ, SAVE, PRINT OR SHOW THE PIF'S ROM (1FC00000h-1FC007BFh), PIF RAM, IMEM
 * (04001000h-04001FFFh), or anything else of the console maker's. The only addresses that they touch are named in
 * this file and in the program's own source. Nothing in 1FC00000h-1FCFFFFFh is ever accessed.
 *
 * No 64-bit integer types are used in C: with clang 19, -mabi=32 and -march=mips3, they made the compiler use FPU
 * moves even with -msoft-float (seen while setting this up). build.sh refuses a program that has such moves.
 */
#ifndef N64EMU_MEASURE_LIB_H
#define N64EMU_MEASURE_LIB_H

typedef unsigned int u32;
typedef unsigned short u16;
typedef unsigned char u8;

/* An uncached (KSEG1) pointer to a physical address. */
#define UNCACHED(physical) ((volatile u32 *)(0xA0000000u | (u32)(physical)))
/* The physical address of a KSEG0 or KSEG1 pointer. */
#define PHYSICAL(pointer) ((u32)(pointer) & 0x1FFFFFFFu)

/* From timing.S */
u32 time_load_0(volatile u32 *address);
u32 time_load_1(volatile u32 *address);
u32 time_load_2(volatile u32 *address);
u32 read_count(void);
u32 read_prid(void);
u32 read_fcr0(void);
void data_line_out(void *address);

/* Waits about `ticks` ticks of Count. */
void wait_ticks(u32 ticks);
/* Count ticks in about a second: half of 93.75 MHz. The clock rate is from training and only used for pauses. */
#define TICKS_PER_SECOND 46875000u

/* PI accesses (cartridge space) wait until the PI is idle: PI_STATUS bits 0 (DMA busy) and 1 (I/O busy), from
   n64brew's "Parallel Interface" page. */
void pi_wait(void);
u32 pi_read(u32 physical);
void pi_write(u32 physical, u32 value);

/* The record that a program reports: 32-bit words, shown as lines of text with checksums (see record.c and
   tools/console/decode.py, which reads them back). */
#define RECORD_MAX 320
struct record {
    u32 words[RECORD_MAX];
    u32 count;
};
void record_add(struct record *record, u32 word);
/* Writes the lines of a record as text into `text`, and returns its length. `title` is the first line. */
u32 record_text(const struct record *record, const char *title, char *text, u32 room);

/* The screen: 320x240, 16 bits a pixel, the TV type that libdragon's IPL3 says (0 PAL, 1 NTSC, 2 MPAL). */
void screen_start(u32 tv_type);
/* Draws the lines of `text` (only 0-9, A-F, space and newline are drawn; other lines are left out). */
void screen_text(const char *text);
/* The same for a long text, a page at a time: clears the screen and draws page `page` (from 0) of the drawable
   lines, SCREEN_LINES of them. Returns how many pages there are. */
#define SCREEN_LINES 16
u32 screen_text_page(const char *text, u32 page);

/* Sends text to the computer: over SummerCart64's USB when that cart answers, else to the IS-Viewer buffer for
   emulators. Returns 1 when it went over SummerCart64's USB. */
u32 send_text(const char *text, u32 length);

#endif
