/* Measurement program 2: cache write-back, byte lanes, DMA times, the AI's sample period, Count and Compare, floating
 * point special cases, and the ninth bits of RDRAM. The cases are from CONSOLE-LIST.md (private notes of n64emu).
 *
 * THIS PROGRAM NEVER READS, SAVES, PRINTS OR SHOWS THE PIF'S ROM, PIF RAM, IMEM or anything else of the console
 * maker's. It never touches 1FC00000h-1FCFFFFFh, and never reads IMEM. DMEM is read only for libdragon's boot flags
 * (its first 16 bytes, written by libdragon's IPL3), and is used only after this program wrote it. No TLB entry is
 * written.
 *
 * The record (tools/console/decode.py has the names of every word): its first word is 4E360201h, program 2 format 1.
 * Then groups, each with a first word 47GGNNNNh (group GG, NNNN words follow). The record is sent after every group,
 * so a group that never ends still leaves the ones before it. Groups 0, 1, 3, 5, 6 and 7 cannot hang (every wait has
 * a time limit), and run first, with the VI off so that it does not compete for RDRAM. **Groups 2, 4 and 8 could hang
 * the console, and come last:** 2 takes exceptions through our own handler, 4 changes how the processor's accesses to
 * RDRAM work, and 8 makes 64-bit accesses to RCP registers. The screen is on from group 2.
 *
 * Sources: n64brew's pages MIPS Interface (MI_MODE and EBus mode), Reality Signal Processor/Interface (SP DMA and
 * SP_STATUS), Parallel Interface (PI DMA and PI_STATUS), Audio Interface (its registers and the sample period) and
 * Video Interface (VI_CTRL and VI_ORIGIN), as saved by the owner (CC BY-SA 4.0, facts only), libdragon's
 * boot/README.md (its boot flags), and NEC's VR4300 manual as known from training for the processor's registers.
 */
#include "lib.h"

/* m2.S */
u32 m2_status_setup(void);
u32 m2_status(void);
void m2_trap(void);
void m2_syscall(void);
void m2_dline_discard(volatile void *kseg0);
void m2_iline_discard(volatile void *kseg0);
void m2_iline_fill(volatile void *kseg0);
void m2_cache_iwbi(volatile u32 *kseg0, volatile u32 *kseg1, u32 dirty, u32 *out);
void m2_cache_hwbi(volatile u32 *kseg0, volatile u32 *kseg1, u32 dirty, u32 *out);
void m2_cache_hwb(volatile u32 *kseg0, volatile u32 *kseg1, u32 dirty, u32 *out);
void m2_cache_hinv(volatile u32 *kseg0, volatile u32 *kseg1, u32 dirty, u32 *out);
u32 m2_count_after_0(void), m2_count_after_1(void), m2_count_after_2(void), m2_count_after_3(void);
u32 m2_count_after_4(void), m2_count_after_5(void), m2_count_after_6(void), m2_count_after_7(void);
u32 m2_ip7_count_equal(u32 c), m2_ip7_count_before(u32 c), m2_ip7_count_after(u32 c);
u32 m2_cause_write_zero(void), m2_compare_rewrite(void), m2_compare_far(void);
struct fpu_case {
    u32 fs[2], ft[2], marker[2], fcr31_before, pad0, result[2], fcr31_after, pad1;
} __attribute__((aligned(8)));
typedef void (*fpu_run)(struct fpu_case *);
void m2_fpu_cvt_d_s_from_s(struct fpu_case *), m2_fpu_cvt_s_d_from_d(struct fpu_case *);
void m2_fpu_div_s(struct fpu_case *), m2_fpu_div_d(struct fpu_case *), m2_fpu_cvt_w_s(struct fpu_case *);
void m2_fpu_abs_s(struct fpu_case *), m2_fpu_neg_s(struct fpu_case *), m2_fpu_c_eq_s(struct fpu_case *);
void m2_fpu_cvt_l_d(struct fpu_case *), m2_fpu_mul_s(struct fpu_case *), m2_fpu_sqrt_s(struct fpu_case *);
void m2_ebus_read(volatile u32 *kseg1, u32 *out);
void m2_sd(volatile u32 *kseg1, u32 high, u32 low);
void m2_ld(volatile u32 *kseg1, u32 *out);

/* The exception handler's log (m2.S): count, Cause, EPC, FCR31 */
u32 m2_trap_log[4];

#define TITLE "N64EMU MEASURE PROGRAM 2 FORMAT 1"
#define TRIALS 32
#define SECOND TICKS_PER_SECOND

/* Registers (physical addresses) */
#define SP_DMA_SPADDR 0x04040000u
#define SP_DMA_RAMADDR 0x04040004u
#define SP_DMA_RDLEN 0x04040008u
#define SP_DMA_WRLEN 0x0404000Cu
#define SP_STATUS 0x04040010u
#define MI_MODE 0x04300000u
#define MI_VERSION 0x04300004u
#define VI_CTRL 0x04400000u
#define VI_ORIGIN 0x04400004u
#define VI_X_SCALE 0x04400030u
#define VI_Y_SCALE 0x04400034u
#define AI_DRAM_ADDR 0x04500000u
#define AI_LENGTH 0x04500004u
#define AI_CONTROL 0x04500008u
#define AI_STATUS 0x0450000Cu
#define AI_DACRATE 0x04500010u
#define AI_BITRATE 0x04500014u
#define PI_DRAM_ADDR 0x04600000u
#define PI_CART_ADDR 0x04600004u
#define PI_WR_LEN 0x0460000Cu
#define PI_STATUS 0x04600010u
#define PI_BSD_DOM1 0x04600014u /* LAT, PWD, PGS, RLS follow at +0, +4, +8, +C */

/* Our memory. Everything in .uncached is only written through KSEG1, except the lines that group 1 and 4 handle on
   purpose, which are put out of the cache again. */
static u32 cache_lines[32] __attribute__((section(".uncached"), aligned(64)));
static u32 pi_buffer[128] __attribute__((section(".uncached"), aligned(64)));
static u32 ninth[16] __attribute__((section(".uncached"), aligned(64)));
/* 136 KiB of zeros for the AI and the SP DMA. The AI's buffers start 100h past an 8 KiB boundary, so that none ends
   on one (the Audio Interface page's "delayed-carry" fault). */
static u32 zeros[(0x22000) / 4] __attribute__((section(".uncached"), aligned(0x2000)));
/* What a PI DMA reads from the cartridge, for the ninth bits */
static const u32 ninth_source[8] __attribute__((aligned(16))) = {
    0x80808080u, 0x80808080u, 0x80808080u, 0x80808080u, 0x7F7F7F7Fu, 0x7F7F7F7Fu, 0x7F7F7F7Fu, 0x7F7F7F7Fu,
};

static struct record record;
static char text[6144];
static u32 text_length;
static u32 group_first;
static u32 group_id;
static u32 screen_on;
static u32 tv_type;
static u32 elf_rom; /* where the ELF file starts in the cartridge's space (PI address) */

static void add(u32 word) { record_add(&record, word); }

static void publish(void) {
    text_length = record_text(&record, TITLE, text, sizeof text);
    send_text(text, text_length);
    if (screen_on) {
        (void)screen_text_page(text, 0);
    }
}

static void group_begin(u32 id) {
    group_id = id;
    group_first = record.count;
    add(0);
}

static void group_end(void) {
    record.words[group_first] = 0x47000000u | (group_id << 16) | (record.count - group_first - 1);
    publish();
}

static volatile u32 *reg(u32 physical) { return UNCACHED(physical); }

/* Waits while (register & mask) != 0, at most `limit` ticks. Returns 1 when it cleared in time. */
static u32 wait_clear(u32 physical, u32 mask, u32 limit) {
    u32 start = read_count();
    while (*reg(physical) & mask) {
        if (read_count() - start > limit) {
            return 0;
        }
    }
    return 1;
}

/* The PI address of a byte of our loaded ELF: libdragon's README says that boot flags bytes 12-13 are where the ELF
   starts in the ROM, in 256-byte pages; our ELF has one segment whose file offset is its address - 80000000h. */
static u32 rom_address(const volatile void *pointer) { return elf_rom + ((u32)pointer - 0x80000000u); }

/* --- Group 0: the console ----------------------------------------------------------------------------------- */

static void group_console(u32 status_before) {
    group_begin(0);
    add(read_prid());
    add(read_fcr0());
    add(*reg(MI_VERSION));
    add(*UNCACHED(0x04000000u)); /* libdragon's boot flags, DMEM 0-15 */
    add(*UNCACHED(0x04000004u));
    add(*UNCACHED(0x04000008u));
    add(*UNCACHED(0x0400000Cu));
    add(status_before);
    add(m2_status());
    /* The handler: one SYSCALL must give one exception with ExcCode 8, at m2_syscall */
    m2_trap_log[0] = 0;
    m2_syscall();
    add(m2_trap_log[0]);
    add(m2_trap_log[1]);
    add(m2_trap_log[2] - (u32)m2_syscall); /* 0 when EPC was the SYSCALL */
    group_end();
}

/* --- Group 1: CACHE operations on clean and dirty lines ----------------------------------------------------- */

static void group_cache(void) {
    typedef void (*cache_case)(volatile u32 *, volatile u32 *, u32, u32 *);
    static const struct {
        cache_case run;
        u32 dirty;
    } cases[6] = {
        {m2_cache_iwbi, 0}, {m2_cache_iwbi, 1}, {m2_cache_hwbi, 0},
        {m2_cache_hwbi, 1}, {m2_cache_hwb, 0},  {m2_cache_hinv, 1},
    };
    group_begin(1);
    for (u32 i = 0; i < 6; i++) {
        volatile u32 *line = &cache_lines[i * 4]; /* a 16-byte line of its own */
        u32 out[4] = {0, 0, 0, 0};
        m2_dline_discard(line);
        cases[i].run(line, UNCACHED(PHYSICAL(line)), cases[i].dirty, out);
        m2_dline_discard(line); /* never leave a line of .uncached in the cache */
        for (u32 j = 0; j < 4; j++) {
            add(out[j]);
        }
    }
    group_end();
}

/* --- Group 3: byte lanes of small accesses to an RCP register ----------------------------------------------- */

/* VI_ORIGIN: its bits 23-0 can be written and read back (n64brew's Video Interface page). With VI_CTRL's TYPE at 0
   the VI is off ("no data and no sync"), so the origin is used by nothing: writing it changes nothing else. */
static void group_byte_lanes(void) {
    group_begin(3);
    volatile u32 *origin = reg(VI_ORIGIN);
    add(*reg(VI_CTRL)); /* what libdragon's IPL3 left */
    *reg(VI_CTRL) = 0;
    wait_ticks(SECOND / 50);
    *origin = 0x00C3C3C3u;
    add(*origin);
    for (u32 k = 0; k < 4; k++) {
        *origin = 0x00C3C3C3u;
        *(volatile u8 *)((u32)origin + k) = 0x5A;
        add(*origin);
    }
    for (u32 k = 0; k < 4; k += 2) {
        *origin = 0x00C3C3C3u;
        *(volatile u16 *)((u32)origin + k) = 0x5AA5;
        add(*origin);
    }
    *origin = 0x00A1B2C3u;
    for (u32 k = 0; k < 4; k++) {
        add((u32)(int)*(volatile signed char *)((u32)origin + k));
    }
    for (u32 k = 0; k < 4; k += 2) {
        add((u32)(int)*(volatile short *)((u32)origin + k));
    }
    *origin = 0;
    group_end();
}

/* --- Group 5: DMA times ------------------------------------------------------------------------------------ */

static void least_most(u32 ticks, u32 *least, u32 *most) {
    *least = ticks < *least ? ticks : *least;
    *most = ticks > *most ? ticks : *most;
}

static void group_dma_times(void) {
    group_begin(5);
    u32 sp_status = *reg(SP_STATUS);
    add(sp_status);
    static const u32 sp_lengths[3] = {8, 128, 4096};
    for (u32 n = 0; n < 3; n++) {
        u32 least = 0xFFFFFFFFu, most = 0, failures = 0;
        for (u32 trial = 0; trial < TRIALS && (sp_status & 1u); trial++) { /* only with the RSP halted */
            if (!wait_clear(SP_STATUS, 0xCu, SECOND / 10)) {
                failures++;
                continue;
            }
            *reg(SP_DMA_SPADDR) = 0; /* DMEM 0 */
            *reg(SP_DMA_RAMADDR) = PHYSICAL(zeros);
            u32 start = read_count();
            *reg(SP_DMA_RDLEN) = sp_lengths[n] - 1;
            u32 done = wait_clear(SP_STATUS, 0xCu, SECOND / 10); /* DMA_BUSY and DMA_FULL */
            u32 ticks = read_count() - start;
            if (done) {
                least_most(ticks, &least, &most);
            } else {
                failures++;
            }
        }
        add(least);
        add(most);
        add(failures);
    }
    for (u32 i = 0; i < 4; i++) {
        add(*reg(PI_BSD_DOM1 + 4 * i)); /* LAT, PWD, PGS, RLS as left by the boot */
    }
    static const u32 pi_lengths[2] = {128, 512};
    u32 mismatches = 0;
    for (u32 n = 0; n < 2; n++) {
        u32 least = 0xFFFFFFFFu, most = 0, failures = 0;
        for (u32 trial = 0; trial < TRIALS; trial++) {
            if (!wait_clear(PI_STATUS, 3u, SECOND / 10)) {
                failures++;
                continue;
            }
            *reg(PI_DRAM_ADDR) = PHYSICAL(pi_buffer);
            *reg(PI_CART_ADDR) = rom_address((const void *)0x80000400u); /* our own code, as the ROM has it */
            u32 start = read_count();
            *reg(PI_WR_LEN) = pi_lengths[n] - 1; /* from the cartridge into RDRAM */
            u32 done = wait_clear(PI_STATUS, 3u, SECOND / 10);
            u32 ticks = read_count() - start;
            *reg(PI_STATUS) = 2; /* clears the PI interrupt */
            if (done) {
                least_most(ticks, &least, &most);
            } else {
                failures++;
            }
        }
        add(least);
        add(most);
        add(failures);
    }
    /* The bytes that came are our code: if they differ, the ROM address was wrong (the times still stand) */
    for (u32 i = 0; i < 128; i++) {
        mismatches += UNCACHED(PHYSICAL(pi_buffer))[i] != UNCACHED(0x400u)[i];
    }
    add(mismatches);
    add(TRIALS);
    group_end();
}

/* --- Group 6: the AI's sample period --------------------------------------------------------------------------- */

/* Plays `bytes` of silence at DACRATE `rate`: the time from the write of AI_LENGTH until AI_LENGTH reads 0, and
   until AI_STATUS's BUSY (bit 30) clears. Two rates and two lengths let decode.py find whether a sample lasts
   DACRATE + 1 or DACRATE clocks of the VI without knowing either clock's rate. */
static void ai_play(u32 rate, u32 bytes) {
    volatile u32 *buffer = UNCACHED(PHYSICAL(zeros) + 0x100u);
    *reg(AI_CONTROL) = 0;
    (void)wait_clear(AI_STATUS, 0xC0000000u, 2 * SECOND);
    *reg(AI_DACRATE) = rate;
    /* BITRATE 3: the page asks for a half-bit clock at least 66 times faster than the samples, which needs
       (DACRATE + 1) >= 132 * (BITRATE + 1), true for both rates here */
    *reg(AI_BITRATE) = 3;
    *reg(AI_DRAM_ADDR) = PHYSICAL(buffer);
    *reg(AI_CONTROL) = 1;
    u32 start = read_count();
    *reg(AI_LENGTH) = bytes;
    u32 length_zero = 0xFFFFFFFFu, busy_clear = 0xFFFFFFFFu;
    while (read_count() - start < 3 * SECOND) {
        u32 now = read_count() - start;
        if (length_zero == 0xFFFFFFFFu && (*reg(AI_LENGTH) & 0x3FFFFu) == 0) {
            length_zero = now;
        }
        if (now > SECOND / 1000 && !(*reg(AI_STATUS) & 0xC0000000u)) {
            busy_clear = read_count() - start;
            break;
        }
    }
    *reg(AI_CONTROL) = 0;
    *reg(AI_STATUS) = 0; /* acknowledges the AI interrupt */
    add(length_zero);
    add(busy_clear);
}

static void group_ai(void) {
    group_begin(6);
    for (u32 i = 0; i < 0x22000 / 4; i++) {
        UNCACHED(PHYSICAL(zeros))[i] = 0;
    }
    add(1103);
    add(599);
    add(0x1FE00);
    add(0xFF00);
    ai_play(1103, 0x1FE00);
    ai_play(599, 0x1FE00);
    ai_play(1103, 0xFF00);
    ai_play(599, 0xFF00);
    group_end();
}

/* --- Group 7: Count and Compare ------------------------------------------------------------------------------ */

static void group_count(void) {
    group_begin(7);
    add(m2_count_after_0());
    add(m2_count_after_1());
    add(m2_count_after_2());
    add(m2_count_after_3());
    add(m2_count_after_4());
    add(m2_count_after_5());
    add(m2_count_after_6());
    add(m2_count_after_7());
    const u32 c = 0x10000000u;
    add(m2_compare_far()); /* IP7 is clear here */
    add(m2_ip7_count_equal(c));
    (void)m2_compare_far();
    add(m2_ip7_count_after(c));
    (void)m2_compare_far();
    add(m2_ip7_count_before(c));
    add(m2_cause_write_zero());
    add(m2_compare_rewrite());
    (void)m2_compare_far();
    group_end();
}

/* --- Group 2: floating point (takes exceptions through our handler) ------------------------------------------ */

static void group_fpu(void) {
    static const struct {
        fpu_run run;
        u32 fs0, fs1, ft0, fcr31;
    } cases[17] = {
        {m2_fpu_cvt_d_s_from_s, 0x7F800000u, 0, 0, 0},          /* +infinity S to D */
        {m2_fpu_cvt_d_s_from_s, 0xFF800000u, 0, 0, 0},          /* -infinity S to D */
        {m2_fpu_cvt_s_d_from_d, 0x7FF00000u, 0, 0, 0},          /* +infinity D to S */
        {m2_fpu_cvt_s_d_from_d, 0xFFF00000u, 0, 0, 0},          /* -infinity D to S */
        {m2_fpu_div_s, 0, 0, 0, 0},                              /* 0/0 in S: the default NaN */
        {m2_fpu_div_d, 0, 0, 0, 0},                              /* 0/0 in D */
        {m2_fpu_cvt_d_s_from_s, 0x7FC00000u, 0, 0, 0},          /* signalling NaN (manual: top fraction bit set) S to D */
        {m2_fpu_cvt_s_d_from_d, 0x7FF80000u, 0, 0, 0},          /* signalling NaN D to S */
        {m2_fpu_cvt_w_s, 0x7FC00000u, 0, 0, 0},                 /* signalling NaN to a whole number */
        {m2_fpu_abs_s, 0x7F800001u, 0, 0, 0},                   /* quiet NaN in ABS */
        {m2_fpu_neg_s, 0x7F800001u, 0, 0, 0},                   /* quiet NaN in NEG */
        {m2_fpu_c_eq_s, 0x7FC00000u, 0, 0x3F800000u, 0},        /* C.EQ.S of a signalling NaN and 1 */
        {m2_fpu_div_s, 0x00000001u, 0, 0, 0},                   /* a denormal number divided by zero */
        {m2_fpu_cvt_l_d, 0xC3400000u, 0, 0, 0},                 /* -2^53 to L */
        {m2_fpu_mul_s, 0x00800000u, 0, 0x3F000000u, 1u << 24},  /* 2^-126 * 0.5 with FS: a denormal result */
        {m2_fpu_sqrt_s, 0xBF800000u, 0, 0, 0},                  /* sqrt(-1): the default NaN again */
        {m2_fpu_div_s, 0x3F800000u, 0, 0, 0},                   /* 1/0: a control, infinity and Z */
    };
    group_begin(2);
    for (u32 i = 0; i < 17; i++) {
        struct fpu_case c = {{cases[i].fs0, cases[i].fs1}, {cases[i].ft0, 0}, {0xDEADBEEFu, 0xDEADBEEFu},
                             cases[i].fcr31, 0, {0xDEADBEEFu, 0xDEADBEEFu}, 0, 0};
        m2_trap_log[0] = 0;
        m2_trap_log[1] = 0;
        m2_trap_log[3] = 0;
        cases[i].run(&c);
        add(c.result[0]);
        add(c.result[1]);
        add(m2_trap_log[0] ? m2_trap_log[3] : c.fcr31_after);
        add((m2_trap_log[0] << 16) | (m2_trap_log[1] & 0xFFFFu));
    }
    group_end();
}

/* --- Group 4: the ninth bits, read in EBus mode --------------------------------------------------------------- */

static u32 ebus_bad;

static void ebus_add(volatile u32 *kseg1, u32 words) {
    static u32 out[4] __attribute__((aligned(16)));
    for (u32 at = 0; at < words; at += 2) {
        out[0] = out[1] = out[2] = out[3] = 0; /* out is in the data cache now */
        wait_ticks(2000);                     /* earlier writes have reached RDRAM */
        for (u32 line = 0; line < 96; line += 32) {
            m2_iline_fill((volatile void *)((u32)m2_ebus_read + line));
        }
        m2_ebus_read(kseg1 + at, out);
        if (*reg(MI_MODE) & 0x100u) { /* EBus mode still on: clear it again */
            *reg(MI_MODE) = 0x200u;
            ebus_bad += 0x10000u;
        }
        if (!(out[2] & 0x100u) || (out[3] & 0x100u)) {
            ebus_bad++;
        }
        add(out[0]);
        add(out[1]);
    }
}

static void ninth_fill(u32 kind, u32 byte) {
    volatile u32 *words = UNCACHED(PHYSICAL(ninth));
    u32 word = byte * 0x01010101u;
    switch (kind) {
    case 0: /* bytes */
        for (u32 i = 0; i < 16; i++) {
            ((volatile u8 *)words)[i] = (u8)byte;
        }
        break;
    case 1: /* halfwords */
        for (u32 i = 0; i < 8; i++) {
            ((volatile u16 *)words)[i] = (u16)word;
        }
        break;
    case 2: /* words */
        for (u32 i = 0; i < 4; i++) {
            words[i] = word;
        }
        break;
    case 3: /* doublewords */
        m2_sd(words, word, word);
        m2_sd(words + 2, word, word);
        break;
    case 4: /* a cache line: stores through the cache, then the line is written back */
        m2_dline_discard(ninth);
        for (u32 i = 0; i < 4; i++) {
            ((volatile u32 *)ninth)[i] = word;
        }
        data_line_out((void *)ninth);
        break;
    }
}

static void group_ninth_bits(void) {
    group_begin(4);
    volatile u32 *words = UNCACHED(PHYSICAL(ninth));
    ebus_bad = 0;
    /* Which bit is which byte's: all bytes 00h, then one byte 80h */
    for (u32 j = 0; j < 8; j++) {
        words[0] = 0;
        words[1] = 0;
        ((volatile u8 *)words)[j] = 0x80;
        ebus_add(words, 2);
    }
    /* Each size of write, with every byte 7Fh, then 80h: 16 bytes, read as 4 words */
    for (u32 kind = 0; kind < 5; kind++) {
        ninth_fill(kind, 0x7F);
        ebus_add(words, 4);
        ninth_fill(kind, 0x80);
        ebus_add(words, 4);
    }
    /* A PI DMA from the cartridge, of 80h bytes and then 7Fh bytes */
    for (u32 half = 0; half < 2; half++) {
        ninth_fill(2, 0);
        (void)wait_clear(PI_STATUS, 3u, SECOND / 10);
        *reg(PI_DRAM_ADDR) = PHYSICAL(ninth);
        *reg(PI_CART_ADDR) = rom_address(&ninth_source[half * 4]);
        *reg(PI_WR_LEN) = 15;
        (void)wait_clear(PI_STATUS, 3u, SECOND / 10);
        *reg(PI_STATUS) = 2;
        ebus_add(words, 4);
    }
    /* An SP DMA from DMEM (written by this program at 800h) to RDRAM */
    for (u32 half = 0; half < 2; half++) {
        ninth_fill(2, 0);
        for (u32 i = 0; i < 4; i++) {
            UNCACHED(0x04000800u)[i] = half ? 0x7F7F7F7Fu : 0x80808080u;
        }
        (void)wait_clear(SP_STATUS, 0xCu, SECOND / 10);
        *reg(SP_DMA_SPADDR) = 0x800;
        *reg(SP_DMA_RAMADDR) = PHYSICAL(ninth);
        *reg(SP_DMA_WRLEN) = 15;
        (void)wait_clear(SP_STATUS, 0xCu, SECOND / 10);
        ebus_add(words, 4);
    }
    add(ebus_bad);
    add(*reg(MI_MODE));
    group_end();
}

/* --- Group 8: 64-bit accesses to an RCP register -------------------------------------------------------------- */

/* VI_X_SCALE and VI_Y_SCALE (an aligned pair): writing them changes nothing but the picture's scale. An exception goes
   to our handler, which is counted. */
static void group_wide(void) {
    group_begin(8);
    *reg(VI_X_SCALE) = 0;
    *reg(VI_Y_SCALE) = 0;
    m2_trap_log[0] = 0;
    m2_sd(reg(VI_X_SCALE), 0x0ABC0DEFu, 0x03210654u);
    add(*reg(VI_X_SCALE));
    add(*reg(VI_Y_SCALE));
    u32 wide[2] = {0xDEADBEEFu, 0xDEADBEEFu};
    m2_ld(reg(VI_X_SCALE), wide);
    add(wide[0]);
    add(wide[1]);
    add((m2_trap_log[0] << 16) | (m2_trap_log[1] & 0xFFFFu));
    screen_start(tv_type); /* the picture as it was */
    group_end();
}

int main(void) {
    u32 status_before = m2_status_setup();
    /* Every exception goes to m2_trap: "J m2_trap; NOP" at 80000180h, written uncached, with the data cache's line
       dropped before (so that no old line is written over it) and the instruction cache's line after. */
    m2_dline_discard((volatile void *)0x80000180u);
    UNCACHED(0x180u)[0] = 0x08000000u | (((u32)m2_trap >> 2) & 0x03FFFFFFu);
    UNCACHED(0x180u)[1] = 0;
    (void)*UNCACHED(0x180u);
    m2_iline_discard((volatile void *)0x80000180u);

    u32 flags = *UNCACHED(0x04000008u);
    tv_type = (flags >> 16) & 0xFFu;
    elf_rom = 0x10000000u + ((*UNCACHED(0x0400000Cu) >> 16) << 8);

    record_add(&record, 0x4E360201u);
    group_console(status_before);
    group_cache();
    group_byte_lanes();
    group_dma_times();
    group_ai();
    group_count();
    /* The groups that could hang the console: the record so far has been sent */
    screen_on = 1;
    screen_start(tv_type);
    publish();
    group_fpu();
    group_ninth_bits();
    group_wide();

    /* The whole record every two seconds, and the next page of it on the screen every four */
    u32 pages = screen_text_page(text, 0);
    for (u32 round = 0;; round++) {
        send_text(text, text_length);
        if (round % 2 == 0 && pages > 1) {
            (void)screen_text_page(text, (round / 2) % pages);
        }
        wait_ticks(2 * SECOND);
    }
}

void *memset(void *destination, int value, unsigned int count) {
    u8 *to = destination;
    while (count--) {
        *to++ = (u8)value;
    }
    return destination;
}

void *memcpy(void *destination, const void *source, unsigned int count) {
    u8 *to = destination;
    const u8 *from = source;
    while (count--) {
        *to++ = *from++;
    }
    return destination;
}
