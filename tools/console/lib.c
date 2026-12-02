/* Hardware access, the record's text, the screen and the output of our measurement programs.
 *
 * THIS PROGRAM NEVER READS, SAVES, PRINTS OR SHOWS THE PIF'S ROM, PIF RAM, IMEM or anything else of the console
 * maker's (see lib.h). Every address that it touches is named below.
 *
 * Sources: n64brew's "Video Interface", "Parallel Interface" and "MIPS Interface" pages as saved by the owner
 * (CC BY-SA 4.0; facts only), and SummerCart64's docs/01_memory_map.md, 02_n64_commands.md and
 * 03_usb_interface.md at commit a1e7996d2cbe (GPL-3.0; facts only). Guesses are called guesses.
 */
#include "lib.h"

/* --- Time and the PI --------------------------------------------------------------------------------------- */

void wait_ticks(u32 ticks) {
    u32 start = read_count();
    while (read_count() - start < ticks) {
    }
}

#define PI_STATUS 0x04600010u

void pi_wait(void) {
    while (*UNCACHED(PI_STATUS) & 3u) {
    }
}

u32 pi_read(u32 physical) {
    pi_wait();
    return *UNCACHED(physical);
}

void pi_write(u32 physical, u32 value) {
    pi_wait();
    *UNCACHED(physical) = value;
}

/* --- The record ---------------------------------------------------------------------------------------------- */

void record_add(struct record *record, u32 word) {
    if (record->count < RECORD_MAX) {
        record->words[record->count++] = word;
    }
}

/* CRC-8 with polynomial 07h and start value 0, over the line number and the line's words (big-endian). */
static u8 crc8(u8 crc, u8 byte) {
    crc ^= byte;
    for (int bit = 0; bit < 8; bit++) {
        crc = (crc & 0x80) ? (u8)((crc << 1) ^ 0x07) : (u8)(crc << 1);
    }
    return crc;
}

/* CRC-32 (the reflected polynomial EDB88320h, as zlib's), over all words (big-endian). */
static u32 crc32_word(u32 crc, u32 word) {
    for (int shift = 24; shift >= 0; shift -= 8) {
        crc ^= (word >> shift) & 0xFFu;
        for (int bit = 0; bit < 8; bit++) {
            crc = (crc & 1u) ? (crc >> 1) ^ 0xEDB88320u : crc >> 1;
        }
    }
    return crc;
}

static const char HEX[] = "0123456789ABCDEF";

static u32 put_hex(char *text, u32 at, u32 room, u32 value, int digits) {
    for (int digit = digits - 1; digit >= 0; digit--) {
        if (at < room) {
            text[at++] = HEX[(value >> (digit * 4)) & 0xFu];
        }
    }
    return at;
}

static u32 put_char(char *text, u32 at, u32 room, char c) {
    if (at < room) {
        text[at++] = c;
    }
    return at;
}

/* One line: "NN WWWWWWWW WWWWWWWW WWWWWWWW CC", with the line number NN, three words, and the CRC-8 CC. */
static u32 put_line(char *text, u32 at, u32 room, u32 number, const u32 words[3]) {
    u8 crc = crc8(0, (u8)number);
    at = put_hex(text, at, room, number, 2);
    for (int i = 0; i < 3; i++) {
        at = put_char(text, at, room, ' ');
        at = put_hex(text, at, room, words[i], 8);
        for (int shift = 24; shift >= 0; shift -= 8) {
            crc = crc8(crc, (u8)(words[i] >> shift));
        }
    }
    at = put_char(text, at, room, ' ');
    at = put_hex(text, at, room, crc, 2);
    return put_char(text, at, room, '\n');
}

u32 record_text(const struct record *record, const char *title, char *text, u32 room) {
    u32 at = 0;
    while (*title) {
        at = put_char(text, at, room, *title++);
    }
    at = put_char(text, at, room, '\n');
    u32 crc = 0xFFFFFFFFu;
    for (u32 i = 0; i < record->count; i++) {
        crc = crc32_word(crc, record->words[i]);
    }
    u32 line = 0;
    for (u32 first = 0; first < record->count; first += 3, line++) {
        u32 words[3] = {0, 0, 0};
        for (u32 i = 0; i < 3 && first + i < record->count; i++) {
            words[i] = record->words[first + i];
        }
        at = put_line(text, at, room, line, words);
    }
    /* The last line, number FF: how many words there are, and their CRC-32 */
    u32 end[3] = {record->count, ~crc, 0};
    at = put_line(text, at, room, 0xFF, end);
    if (at < room) {
        text[at] = 0;
    }
    return at;
}

/* --- The screen ---------------------------------------------------------------------------------------------- */

#define WIDTH 320
#define HEIGHT 240
static u16 framebuffer[WIDTH * HEIGHT] __attribute__((section(".uncached"), aligned(64)));

#define VI_BASE 0x04400000u
enum {
    VI_CTRL = 0x00,
    VI_ORIGIN = 0x04,
    VI_WIDTH = 0x08,
    VI_V_INTR = 0x0C,
    VI_BURST = 0x14,
    VI_V_TOTAL = 0x18,
    VI_H_TOTAL = 0x1C,
    VI_H_TOTAL_LEAP = 0x20,
    VI_H_VIDEO = 0x24,
    VI_V_VIDEO = 0x28,
    VI_V_BURST = 0x2C,
    VI_X_SCALE = 0x30,
    VI_Y_SCALE = 0x34,
};

static void vi(u32 offset, u32 value) { *UNCACHED(VI_BASE + offset) = value; }

void screen_start(u32 tv_type) {
    volatile u16 *pixels = (volatile u16 *)UNCACHED(PHYSICAL(framebuffer));
    for (u32 i = 0; i < WIDTH * HEIGHT; i++) {
        pixels[i] = 0x0001; /* black, RGBA 5551 */
    }
    /* All values are from n64brew's Video Interface page: its examples (BURST), standard values (V_TOTAL and
       H_TOTAL for progressive modes, PAL's LEAP 15h with LEAP_A 3182 and LEAP_B 3183) and typical values
       (H_VIDEO, V_VIDEO, V_BURST). Guesses: LEAP_A = LEAP_B = H_TOTAL for NTSC and MPAL (the page gives no values
       there), and MPAL uses NTSC's values except H_TOTAL (the page gives MPAL's H_TOTAL only). */
    int pal = tv_type == 0;
    vi(VI_ORIGIN, PHYSICAL(framebuffer));
    vi(VI_WIDTH, WIDTH);
    vi(VI_V_INTR, 0x3FF);
    vi(VI_BURST, pal ? 0x0404233Au : 0x03E52239u);
    vi(VI_V_TOTAL, pal ? 625 : 525);
    u32 h_total = pal ? 3177 : tv_type == 2 ? 3089 : 3093;
    vi(VI_H_TOTAL, pal ? (0x15u << 16) | h_total : h_total);
    vi(VI_H_TOTAL_LEAP, pal ? (3182u << 16) | 3183u : (h_total << 16) | h_total);
    vi(VI_H_VIDEO, pal ? (128u << 16) | 768u : (108u << 16) | 748u);
    vi(VI_V_VIDEO, pal ? (0x05Fu << 16) | 0x239u : (0x025u << 16) | 0x1FFu);
    vi(VI_V_BURST, pal ? (0x009u << 16) | 0x26Bu : (0x00Eu << 16) | 0x204u);
    vi(VI_X_SCALE, 0x200); /* 320 pixels over 640: 0.5 in 2.10 */
    vi(VI_Y_SCALE, 0x400); /* 1.0 */
    /* TYPE 16-bit (2), AA_MODE resample (2 << 8: the page's erratum for REPLICATE with X_SCALE 0x200 and
       H_START < 128 does not apply), PIXEL_ADVANCE 3 (the page's advice for the N64). Gamma, dither and
       serration off. */
    vi(VI_CTRL, (3u << 12) | (2u << 8) | 2u);
}

/* Our own 5x7 font (drawn for this program): the digits, A to F, with a slashed zero and a flat-sided B and D so
   that 0, 8, B and D are told apart on a photo. One byte a row, bit 4 is the left column. */
static const u8 FONT[16][7] = {
    {0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E}, /* 0 */
    {0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E}, /* 1 */
    {0x0E, 0x11, 0x01, 0x06, 0x08, 0x10, 0x1F}, /* 2 */
    {0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E}, /* 3 */
    {0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02}, /* 4 */
    {0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E}, /* 5 */
    {0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E}, /* 6 */
    {0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08}, /* 7 */
    {0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E}, /* 8 */
    {0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C}, /* 9 */
    {0x04, 0x0A, 0x11, 0x11, 0x1F, 0x11, 0x11}, /* A */
    {0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E}, /* B */
    {0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E}, /* C */
    {0x1E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1E}, /* D */
    {0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F}, /* E */
    {0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10}, /* F */
};

/* Text cells are 8x12 pixels, and the text starts 24 pixels in from the top and the left, inside a TV's overscan
   (a guess at how much a TV hides). Each glyph pixel is drawn as 1x1. */
#define CELL_W 8
#define CELL_H 12
#define MARGIN 24

static void draw_glyph(u32 column, u32 row, u32 glyph) {
    volatile u16 *pixels = (volatile u16 *)UNCACHED(PHYSICAL(framebuffer));
    u32 x0 = MARGIN + column * CELL_W, y0 = MARGIN + row * CELL_H;
    if (x0 + 5 > WIDTH || y0 + 7 > HEIGHT) {
        return;
    }
    for (u32 y = 0; y < 7; y++) {
        for (u32 x = 0; x < 5; x++) {
            if (FONT[glyph][y] & (0x10u >> x)) {
                pixels[(y0 + y) * WIDTH + x0 + x] = 0xFFFF; /* white */
            }
        }
    }
}

static int glyph_of(char c) {
    if (c >= '0' && c <= '9') {
        return c - '0';
    }
    if (c >= 'A' && c <= 'F') {
        return c - 'A' + 10;
    }
    return -1;
}

/* Draws the drawable lines numbered first..first+count-1 (counting only drawable lines) from the top. Returns how
   many drawable lines there are in all. */
static u32 draw_lines(const char *text, u32 first, u32 count) {
    u32 drawable_lines = 0;
    while (*text) {
        const char *end = text;
        int drawable = 1;
        while (*end && *end != '\n') {
            if (*end != ' ' && glyph_of(*end) < 0) {
                drawable = 0;
            }
            end++;
        }
        if (drawable) {
            if (drawable_lines >= first && drawable_lines - first < count) {
                for (u32 column = 0; text + column < end; column++) {
                    int glyph = glyph_of(text[column]);
                    if (glyph >= 0) {
                        draw_glyph(column, drawable_lines - first, (u32)glyph);
                    }
                }
            }
            drawable_lines++;
        }
        text = *end ? end + 1 : end;
    }
    return drawable_lines;
}

void screen_text(const char *text) { (void)draw_lines(text, 0, 0xFFFFFFFFu); }

u32 screen_text_page(const char *text, u32 page) {
    volatile u16 *pixels = (volatile u16 *)UNCACHED(PHYSICAL(framebuffer));
    for (u32 i = 0; i < WIDTH * HEIGHT; i++) {
        pixels[i] = 0x0001;
    }
    u32 lines = draw_lines(text, page * SCREEN_LINES, SCREEN_LINES);
    return (lines + SCREEN_LINES - 1) / SCREEN_LINES;
}

/* --- Output to the computer -------------------------------------------------------------------------------- */

/* SummerCart64, from its docs/01_memory_map.md: registers at PI 1FFF0000h, an 8 KiB data buffer at 1FFE0000h,
   both reachable only after the KEY sequence. Its docs/02_n64_commands.md: command 'M' (USB_WRITE) sends
   `length` bytes from a PI address to USB. */
#define SC64_SCR 0x1FFF0000u
#define SC64_DATA0 0x1FFF0004u
#define SC64_DATA1 0x1FFF0008u
#define SC64_IDENTIFIER 0x1FFF000Cu
#define SC64_KEY 0x1FFF0010u
#define SC64_BUFFER 0x1FFE0000u
#define SC64_BUFFER_SIZE 8192u
#define SC64_BUSY 0x80000000u
#define SC64_ERROR 0x40000000u
/* Its data type for text. The value 1 is a guess (UNFLoader's text type, from training); receive.py prints every
   type. */
#define SC64_TYPE_TEXT 1u

/* IS-Viewer 64, as nemu64-test's and SummerCart64's documentation describe it: a buffer at PI 13FF0020h and a
   length register at 13FF0014h. Used only when no SummerCart64 answers: for emulators. */
#define ISV_LENGTH 0x13FF0014u
#define ISV_BUFFER 0x13FF0020u
#define ISV_SIZE 0x200u

static u32 word_of(const char *text, u32 length, u32 at) {
    u32 word = 0;
    for (u32 i = 0; i < 4; i++) {
        word = (word << 8) | (at + i < length ? (u8)text[at + i] : 0u);
    }
    return word;
}

static u32 sc64_unlocked(void) {
    pi_write(SC64_KEY, 0);
    pi_write(SC64_KEY, 0x5F554E4Cu);
    pi_write(SC64_KEY, 0x4F434B5Fu);
    return pi_read(SC64_IDENTIFIER) == 0x53437632u; /* "SCv2" */
}

static u32 sc64_send(const char *text, u32 length) {
    if (length > SC64_BUFFER_SIZE) {
        length = SC64_BUFFER_SIZE;
    }
    for (u32 at = 0; at < length; at += 4) {
        pi_write(SC64_BUFFER + at, word_of(text, length, at));
    }
    pi_write(SC64_DATA0, SC64_BUFFER);
    /* The layout of the second argument ("length/type" in the table) is a guess: the type in the top byte and the
       length below it, as in the DATA packet that the computer receives (docs/03_usb_interface.md). */
    pi_write(SC64_DATA1, (SC64_TYPE_TEXT << 24) | length);
    pi_write(SC64_SCR, 'M');
    u32 start = read_count();
    while (pi_read(SC64_SCR) & SC64_BUSY) {
        if (read_count() - start > 2 * TICKS_PER_SECOND) {
            return 0;
        }
    }
    return (pi_read(SC64_SCR) & SC64_ERROR) == 0;
}

static void isviewer_send(const char *text, u32 length) {
    for (u32 first = 0; first < length; first += ISV_SIZE) {
        u32 part = length - first < ISV_SIZE ? length - first : ISV_SIZE;
        for (u32 at = 0; at < part; at += 4) {
            pi_write(ISV_BUFFER + at, word_of(text + first, part, at));
        }
        pi_write(ISV_LENGTH, part);
    }
}

u32 send_text(const char *text, u32 length) {
    if (sc64_unlocked()) {
        return sc64_send(text, length);
    }
    isviewer_send(text, length);
    return 0;
}
