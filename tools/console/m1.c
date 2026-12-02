/* Measurement program 1: which console it is, and how long one load takes when it misses the data cache, when it
 * hits it, and when it is uncached.
 *
 * THIS PROGRAM NEVER READS, SAVES, PRINTS OR SHOWS THE PIF'S ROM, PIF RAM, IMEM (04001000h-04001FFFh) or anything
 * else of the console maker's. It reads the processor's PRId and FCR0, MI_VERSION (04300004h), the first 16 bytes
 * of DMEM (libdragon's own boot flags, as its boot/README.md describes them), and its own memory.
 *
 * The record (decoded by tools/console/decode.py, which has the names):
 *   0      4E360101h: "N6", program 01, record format 01
 *   1-3    PRId, FCR0, MI_VERSION
 *   4      libdragon's boot flags, bytes 0-3: the amount of memory in bytes
 *   5      libdragon's boot flags, bytes 8-11: ROM type, TV type (0 PAL, 1 NTSC, 2 MPAL), reset type (0 cold,
 *          1 warm), console type (0 N64, 1 iQue)
 *   6      trials of each case
 *   7-33   for each phase (0, 1, 2 NOPs between reading Count and the load), for each kind (a hit, a miss, an
 *          uncached load): the least, the most, and the sum of the Count ticks of the timed sequence
 *
 * What it cannot show: a hit's time includes the sequence's own cost, and is the baseline to subtract. A miss can
 * also write back a dirty line of the same cache index (stack or .bss), which would add to some trials. The least of
 * the trials is the figure to compare. Interrupts are off, and the program does nothing else while it measures.
 */
#include "lib.h"

#define TRIALS 64

/* Our own memory to load from. It is written only through KSEG1, so the cached line that is timed is always clean
   (see n64.ld). */
static u32 buffer[1024] __attribute__((section(".uncached"), aligned(64)));

static char text[2048];

typedef u32 (*timed_load)(volatile u32 *);

int main(void) {
    struct record record = {.count = 0};
    record_add(&record, 0x4E360101u);
    record_add(&record, read_prid());
    record_add(&record, read_fcr0());
    record_add(&record, *UNCACHED(0x04300004u)); /* MI_VERSION */
    record_add(&record, *UNCACHED(0x04000000u)); /* DMEM 0-3: libdragon's boot flags */
    u32 flags = *UNCACHED(0x04000008u);          /* DMEM 8-11: libdragon's boot flags */
    record_add(&record, flags);
    record_add(&record, TRIALS);

    volatile u32 *uncached = UNCACHED(PHYSICAL(buffer));
    for (u32 i = 0; i < 1024; i++) {
        uncached[i] = i * 0x01010101u;
    }
    /* Let the processor's write buffer empty before anything is timed (the wait is a guess, and long) */
    wait_ticks(10000);

    volatile u32 *line = &buffer[256];                    /* KSEG0, cached; 16-byte aligned */
    volatile u32 *uncached_line = UNCACHED(PHYSICAL(line)); /* the same memory, uncached */
    static const timed_load timed[3] = {time_load_0, time_load_1, time_load_2};
    for (u32 phase = 0; phase < 3; phase++) {
        timed_load time = timed[phase];
        (void)time(line); /* the sequence's instructions are now in the instruction cache */
        for (u32 kind = 0; kind < 3; kind++) {
            u32 least = 0xFFFFFFFFu, most = 0, sum = 0;
            for (u32 trial = 0; trial < TRIALS; trial++) {
                u32 ticks;
                if (kind == 0) {
                    (void)*line; /* in the cache */
                    ticks = time(line);
                } else if (kind == 1) {
                    data_line_out((void *)line); /* not in the cache */
                    ticks = time(line);
                } else {
                    ticks = time(uncached_line);
                }
                least = ticks < least ? ticks : least;
                most = ticks > most ? ticks : most;
                sum += ticks;
            }
            record_add(&record, least);
            record_add(&record, most);
            record_add(&record, sum);
        }
    }

    u32 length = record_text(&record, "N64EMU MEASURE PROGRAM 1 FORMAT 1", text, sizeof text);
    screen_start((flags >> 16) & 0xFFu);
    screen_text(text);
    /* The same text goes to the computer every two seconds, so that a receiver that starts late still gets it */
    for (;;) {
        send_text(text, length);
        wait_ticks(2 * TICKS_PER_SECOND);
    }
}

/* clang can emit calls to these for struct copies and clears */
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
