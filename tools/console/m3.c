/* Measurement program 3: how long loops of cache misses and writes take, and how long the RDP takes.
 *
 * THIS PROGRAM NEVER READS, SAVES, PRINTS OR SHOWS THE PIF'S ROM, PIF RAM, IMEM or anything else of the console
 * maker's. It never touches 1FC00000h-1FCFFFFFh, and never reads IMEM. DMEM is read only for libdragon's boot flags
 * (its first 16 bytes, written by libdragon's IPL3). No TLB entry is written, and the RSP stays halted.
 *
 * What it touches: its own memory, RDRAM from 100000h to 37FFFFh (which nothing else uses), the MI's MODE, VERSION and INTERRUPT, the
 * VI (off while it measures), the DPC's START, END and STATUS, and what lib.c names.
 *
 * The record (tools/console/decode.py has the names of every word, and fits lines to them): its first word is 4E360301h,
 * program 3 format 1. Then groups, each with a first word 47GGNNNNh (group GG, NNNN words follow). The record is sent after every
 * group. Every wait has a time limit. Times are Count ticks, two processor cycles each, the least and the most of TRIALS.
 *
 * Sources: n64brew's pages MIPS Interface, RDRAM Interface, Video Interface and Reality Display Processor (facts only),
 * libdragon's boot/README.md (its boot flags), and the RDP's commands as known from training.
 */
#include "lib.h"

typedef u32 (*timed)(u32 address, u32 count, u32 step, volatile u32 *uncached);
u32 m3_loads(u32, u32, u32, volatile u32 *), m3_stores(u32, u32, u32, volatile u32 *);
u32 m3_write_backs(u32, u32, u32, volatile u32 *), m3_doubles(u32, u32, u32, volatile u32 *);
u32 m3_gap_0(u32, u32, u32, volatile u32 *), m3_gap_4(u32, u32, u32, volatile u32 *);
u32 m3_gap_8(u32, u32, u32, volatile u32 *), m3_gap_12(u32, u32, u32, volatile u32 *);
u32 m3_gap_16(u32, u32, u32, volatile u32 *), m3_gap_24(u32, u32, u32, volatile u32 *);
u32 m3_gap_32(u32, u32, u32, volatile u32 *), m3_gap_48(u32, u32, u32, volatile u32 *);
void m3_data_cache_empty(void);

#define TITLE "N64EMU MEASURE PROGRAM 3 FORMAT 1"
#define TRIALS 16
#define SECOND TICKS_PER_SECOND

#define MI_MODE 0x04300000u
#define MI_VERSION 0x04300004u
#define MI_INTERRUPT 0x04300008u
#define MI_DP 0x20u
#define VI_CTRL 0x04400000u
#define DPC_START 0x04100000u
#define DPC_END 0x04100004u
#define DPC_STATUS 0x0410000Cu

/* Memory of our own, by bank: RDRAM has banks of 1 MiB with rows of 2 KiB. All of it is a multiple of 8 KiB, the data cache's
   size, so that the same line of each is in the same place of the cache. */
#define HERE 0x00100000u      /* bank 1 */
#define SAME_BANK 0x00140000u /* bank 1, other rows */
#define OTHER_BANK 0x00200000u
#define WARM 0x00150000u      /* what a loop uses when it is only put into the instruction cache */
#define LIST 0x00180000u      /* the RDP's commands: bank 1 */
#define COLOR 0x00280000u     /* what it draws to: bank 2 */
#define DEPTH 0x00300000u     /* bank 3 */
#define KSEG0 0x80000000u
#define KSEG1 0xA0000000u

static struct record record;
static char text[6144];
static u32 text_length;
static u32 group_first;
static u32 group_id;

static void add(u32 word) { record_add(&record, word); }
static volatile u32 *reg(u32 physical) { return UNCACHED(physical); }

static void publish(void) {
    text_length = record_text(&record, TITLE, text, sizeof text);
    send_text(text, text_length);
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

struct times {
    u32 least, most;
};
static void times_start(struct times *times) { times->least = 0xFFFFFFFFu, times->most = 0; }
static void times_note(struct times *times, u32 ticks) {
    times->least = ticks < times->least ? ticks : times->least;
    times->most = ticks > times->most ? ticks : times->most;
}
static void times_add(const struct times *times) {
    add(times->least);
    add(times->most);
}

/* --- Group 0: the console ----------------------------------------------------------------------------------- */

static void group_console(void) {
    group_begin(0);
    add(read_prid());
    add(*reg(MI_VERSION));
    add(*UNCACHED(0x04000000u)); /* libdragon's boot flags, DMEM 0-15 */
    add(*UNCACHED(0x04000004u));
    add(*UNCACHED(0x04000008u));
    add(*UNCACHED(0x0400000Cu));
    add(TRIALS);
    group_end();
}

/* --- Group 1: loops of 32, 128, 256 and 512 accesses ---------------------------------------------------------- */

/* What the data cache has before the loop */
enum before { EMPTY, LOADED, DIRTY_HERE, DIRTY_SAME_BANK, DIRTY_OTHER_BANK };

static void prepare(enum before before) {
    m3_data_cache_empty();
    switch (before) {
    case EMPTY:
        break;
    case LOADED:
        (void)m3_loads(KSEG0 | HERE, 512, 16, UNCACHED(HERE));
        break;
    case DIRTY_HERE:
        (void)m3_stores(KSEG0 | HERE, 512, 16, UNCACHED(HERE));
        break;
    case DIRTY_SAME_BANK:
        (void)m3_stores(KSEG0 | SAME_BANK, 512, 16, UNCACHED(HERE));
        break;
    case DIRTY_OTHER_BANK:
        (void)m3_stores(KSEG0 | OTHER_BANK, 512, 16, UNCACHED(HERE));
        break;
    }
}

static const struct {
    timed run;
    enum before before;
    u32 segment, step;
} loops[9] = {
    {m3_loads, LOADED, KSEG0, 16},           /* hits: what the loop itself takes */
    {m3_loads, EMPTY, KSEG0, 16},            /* misses, in the same row */
    {m3_loads, EMPTY, KSEG0, 2048},          /* misses, each in another row */
    {m3_loads, DIRTY_SAME_BANK, KSEG0, 16},  /* misses, each of which puts a changed line of the same bank out */
    {m3_loads, DIRTY_OTHER_BANK, KSEG0, 16}, /* the same, of another bank */
    {m3_stores, DIRTY_SAME_BANK, KSEG0, 16},
    {m3_write_backs, DIRTY_HERE, KSEG0, 16}, /* only the lines' writes */
    {m3_doubles, EMPTY, KSEG1, 8},           /* 64-bit writes without the cache, in the same row */
    {m3_doubles, EMPTY, KSEG1, 2048},        /* each in another row */
};

static void group_loops(void) {
    static const u32 counts[4] = {32, 128, 256, 512};
    group_begin(1);
    for (u32 kind = 0; kind < 9; kind++) {
        for (u32 n = 0; n < 4; n++) {
            struct times times;
            times_start(&times);
            for (u32 trial = 0; trial < TRIALS; trial++) {
                /* Into the instruction cache, on memory that is not measured */
                (void)loops[kind].run(loops[kind].segment | WARM, 1, 16, UNCACHED(WARM));
                prepare(loops[kind].before);
                times_note(&times, loops[kind].run(loops[kind].segment | HERE, counts[n], loops[kind].step, UNCACHED(HERE)));
            }
            times_add(&times);
        }
    }
    m3_data_cache_empty();
    group_end();
}

/* --- Group 2: 256 writes with something else to do after each --------------------------------------------------- */

static void group_gaps(void) {
    static const timed gaps[8] = {m3_gap_0,  m3_gap_4,  m3_gap_8,  m3_gap_12,
                                  m3_gap_16, m3_gap_24, m3_gap_32, m3_gap_48};
    group_begin(2);
    for (u32 gap = 0; gap < 8; gap++) {
        struct times times;
        times_start(&times);
        for (u32 trial = 0; trial < TRIALS; trial++) {
            (void)gaps[gap](KSEG1 | WARM, 1, 8, UNCACHED(WARM));
            times_note(&times, gaps[gap](KSEG1 | HERE, 256, 8, UNCACHED(HERE)));
        }
        times_add(&times);
    }
    group_end();
}

/* --- The RDP -------------------------------------------------------------------------------------------------- */

static u32 list_length;
static void list_start(void) { list_length = 0; }
static void command(u32 high, u32 low) {
    UNCACHED(LIST)[list_length++] = high;
    UNCACHED(LIST)[list_length++] = low;
}

enum mode { FILL_16, FILL_32, COPY_16, ONE_CYCLE, ONE_CYCLE_READS, ONE_CYCLE_DEPTH, TWO_CYCLES, MODES };

/* Everything is drawn 256 dots wide or less into an image of 256. The blender gives the primitive's color as it is. */
static void set_mode(enum mode mode) {
    static const u32 high[MODES] = {3u << 20, 3u << 20, 2u << 20, 0, 0, 0, 1u << 20};
    u32 low = mode == ONE_CYCLE_READS   ? 0x40u  /* IMAGE_READ_EN */
              : mode == ONE_CYCLE_DEPTH ? 0x74u  /* and Z_UPDATE_EN, Z_COMPARE_EN, Z_SOURCE_SEL */
                                        : 0;
    command(0xE7000000u, 0);                                             /* Sync Pipe */
    command(0xFF000000u | (mode == FILL_32 ? 3u : 2u) << 19 | 255, COLOR); /* Set Color Image */
    command(0xFE000000u, DEPTH);                                         /* Set Mask Image */
    command(0xED000000u, (256u << 2) << 12 | (256u << 2));               /* Set Scissor */
    command(0xEF000000u | high[mode], low);                              /* Set Other Modes */
    command(0xF7000000u, 0x12341234u);                                   /* Set Fill Color */
    command(0xFA000000u, 0x406080FFu);                                   /* Set Primitive Color */
    command(0xEE000000u, 0);                                             /* Set Primitive Depth */
    /* Set Combine Mode: (0 - 0) * 0 + the primitive's color, in both cycles, and the same for alpha */
    command(0xFC000000u | 15u << 20 | 31u << 15 | 7u << 12 | 7u << 9 | 15u << 5 | 31u,
            15u << 28 | 15u << 24 | 7u << 21 | 7u << 18 | 3u << 15 | 7u << 12 | 3u << 9 | 3u << 6 | 7u << 3 | 3u);
    command(0xF5000000u | 2u << 19 | 16u << 9, 0);                       /* Set Tile: 16 bits, 16 words a line */
    command(0xF2000000u, (63u << 2) << 12 | (31u << 2));                 /* Set Tile Size */
}

static void rectangle(enum mode mode, u32 width, u32 height) {
    /* In fill and copy mode, the last row and column are drawn too */
    u32 less = mode <= COPY_16 ? 1 : 0;
    u32 corner = ((width - less) << 2) << 12 | ((height - less) << 2);
    if (mode == COPY_16) {
        command(0xE4000000u | corner, 0);
        command(0, 4u << 26 | 1u << 10); /* four texels a cycle, and one row a line */
    } else {
        command(0xF6000000u | corner, 0);
    }
}

static void rdp_start(void) {
    *reg(MI_MODE) = 0x800u;    /* clears the DP interrupt */
    *reg(DPC_STATUS) = 0x15u;  /* clears XBUS, FREEZE and FLUSH */
    *reg(DPC_START) = LIST;
    *reg(DPC_END) = LIST + list_length * 4;
}

/* Until the full sync's interrupt. Returns 0 when it did not come in time. */
static u32 rdp_wait(void) {
    u32 start = read_count();
    while (!(*reg(MI_INTERRUPT) & MI_DP)) {
        if (read_count() - start > SECOND / 4) {
            return 0;
        }
    }
    return 1;
}

static u32 failures;

/* Times the list, with its full sync, from the write of DPC_END's end to the interrupt */
static struct times rdp_times(void) {
    struct times times;
    times_start(&times);
    command(0xE9000000u, 0); /* Sync Full */
    for (u32 trial = 0; trial < TRIALS; trial++) {
        u32 start = read_count();
        rdp_start();
        u32 done = rdp_wait();
        u32 ticks = read_count() - start;
        if (done) {
            times_note(&times, ticks);
        } else {
            failures++;
        }
    }
    return times;
}

/* --- Group 3: the RDP alone ------------------------------------------------------------------------------------ */

static void group_rdp(void) {
    static const u32 sizes[6][2] = {{16, 16}, {16, 64}, {64, 16}, {64, 64}, {256, 16}, {256, 64}};
    static const u32 commands[5] = {0, 16, 64, 256, 1024};
    static const u32 many[4] = {1, 8, 32, 128};
    struct times times;
    group_begin(3);
    failures = 0;
    for (u32 n = 0; n < 5; n++) { /* commands that draw nothing */
        list_start();
        for (u32 i = 0; i < commands[n]; i++) {
            command(0xFA000000u, i);
        }
        times = rdp_times();
        times_add(&times);
    }
    for (u32 mode = 0; mode < MODES; mode++) {
        for (u32 n = 0; n < 6; n++) {
            list_start();
            set_mode(mode);
            rectangle(mode, sizes[n][0], sizes[n][1]);
            times = rdp_times();
            times_add(&times);
        }
    }
    for (u32 n = 0; n < 4; n++) { /* many small ones: 16 by 4, 1 cycle */
        list_start();
        set_mode(ONE_CYCLE);
        for (u32 i = 0; i < many[n]; i++) {
            rectangle(ONE_CYCLE, 16, 4);
        }
        times = rdp_times();
        times_add(&times);
    }
    add(failures);
    group_end();
}

/* --- Group 4: the processor's accesses while the RDP draws -------------------------------------------------------- */

static void group_together(void) {
    static const enum mode modes[3] = {FILL_16, ONE_CYCLE, ONE_CYCLE_DEPTH};
    static const u32 rectangles[3] = {40, 10, 10}; /* long enough for the loop below */
    group_begin(4);
    failures = 0;
    for (u32 n = 0; n < 3; n++) {
        list_start();
        set_mode(modes[n]);
        for (u32 i = 0; i < rectangles[n]; i++) {
            rectangle(modes[n], 256, 64);
        }
        struct times alone = rdp_times();
        times_add(&alone);
        for (u32 writes = 0; writes < 2; writes++) {
            timed run = writes ? m3_doubles : m3_loads;
            u32 base = (writes ? KSEG1 : KSEG0) | HERE, step = writes ? 8 : 16;
            struct times loop, all;
            u32 busy = 0;
            times_start(&loop);
            times_start(&all);
            for (u32 trial = 0; trial < TRIALS; trial++) {
                (void)run((writes ? KSEG1 : KSEG0) | WARM, 1, 16, UNCACHED(WARM));
                m3_data_cache_empty();
                u32 start = read_count();
                rdp_start();
                times_note(&loop, run(base, 512, step, UNCACHED(HERE)));
                busy += !(*reg(MI_INTERRUPT) & MI_DP); /* it was drawing until the loop's end */
                if (rdp_wait()) {
                    times_note(&all, read_count() - start);
                } else {
                    failures++;
                }
            }
            times_add(&loop);
            times_add(&all);
            add(busy);
        }
    }
    add(failures);
    group_end();
}

int main(void) {
    u32 tv_type = (*UNCACHED(0x04000008u) >> 16) & 0xFFu;
    *reg(VI_CTRL) = 0; /* the VI reads no memory while this runs */
    wait_ticks(SECOND / 50);
    record_add(&record, 0x4E360301u);
    group_console();
    group_loops();
    group_gaps();
    group_rdp();
    group_together();

    /* The whole record every two seconds, and the next page of it on the screen every four */
    screen_start(tv_type);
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
