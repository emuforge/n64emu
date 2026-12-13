//! The video interface (VI): its registers, lines, fields and interrupt. The picture itself is the
//! RDP crate's ([`crate::parts::Rdp::picture`]).
//!
//! **Source:** n64brew's Video Interface page. What is a guess is named.

use forge_state::state_struct;

use crate::{
    Region,
    time::{Edge, Ratio},
    timing::SHORTEST_LINE,
};

const CONTROL: usize = 0;
const ORIGIN: usize = 1;
const WIDTH: usize = 2;
const INTERRUPT: usize = 3;
pub(crate) const CURRENT: usize = 4;
const V_TOTAL: usize = 6;
const H_TOTAL: usize = 7;
const LEAP: usize = 8;
const H_VIDEO: usize = 9;
const V_VIDEO: usize = 10;
const X_SCALE: usize = 12;
const Y_SCALE: usize = 13;

/// Which bits of each register can be written. VI_V_CURRENT has none.
const WRITABLE: [u32; 16] = [
    0x0001_FBFF, // without the bit that can damage a console: it does nothing here, and is kept
    0x00FF_FFFF,
    0x0000_0FFF,
    0x0000_03FF,
    0,
    0x3FFF_FFFF,
    0x0000_03FF,
    0x001F_0FFF,
    0x0FFF_0FFF,
    0x03FF_03FF,
    0x03FF_03FF,
    0x03FF_03FF,
    0x0FFF_0FFF,
    0x0FFF_0FFF,
    0x0000_007F,
    0xFFFF_FFFF,
];

impl Region {
    /// The VI's clock, which the sound has too.
    ///
    /// The VI's page says how many of them the colour carrier of the television's standard has: 13.6 for NTSC and MPAL,
    /// and 11.2 for PAL. **The carriers' frequencies are television standards, and not this console's. They are from what an agent knew from
    /// its training, and were not compared with the standards:** 315/88 MHz, 4.43361875 MHz and 3.57561149 MHz.
    pub(crate) const fn clock(self) -> Ratio {
        match self {
            // 315 / 88 * 13.6 MHz
            Self::Ntsc => Ratio::new(1_071_000_000, 22),
            // 4,433,618.75 * 11.2 Hz
            Self::Pal => Ratio::new(49_656_530, 1),
            // 3,575,611.49 * 13.6 Hz
            Self::Mpal => Ratio::new(48_628_316_264, 1000),
        }
    }

    /// How many clocks a field has while the VI is off. **This is a choice,** so that there are frames. It is what the
    /// page has for the region's usual picture without interlace.
    pub(crate) const fn usual_field(self) -> u64 {
        match self {
            Self::Ntsc => 263 * 3094,
            Self::Pal => 313 * 3178,
            Self::Mpal => 263 * 3090,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Vi {
    registers: [u32; 16],
    /// The line of the field, and which field it is. Both are 0 and stay so while the VI is off.
    line: u32,
    odd: bool,
    /// Where the leap pattern is, from 0 to 4.
    leap: u32,
    /// When the line began, and when the next one does.
    began: Edge,
    next: Edge,
    /// How many fields have begun since the console was turned on.
    pub(crate) fields: u64,
    /// VI_V_VIDEO, as it was when the field began.
    v_video: u32,
    /// The field of the last picture that ended: its number, which of two it is, and its VI_V_VIDEO.
    shown: (u64, bool, u32),
    /// Optional counter-factor override (`2` = stock hardware, `1` = faster CPU per VI frame, `3`/`4` = slower).
    /// Not part of savestate.
    count_per_op: u32,
}
state_struct!(Vi { registers, line, odd, leap, began, next, fields, v_video, shown } skip { count_per_op });

/// What happens as a line begins.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Line {
    pub(crate) interrupt: bool,
    /// The picture is complete.
    pub(crate) picture_ends: bool,
    /// What the VI reads for the line, if it shows something: the address and how many bytes.
    pub(crate) reads: Option<(u32, u32)>,
}

impl Vi {
    pub(crate) fn new(clock: Ratio) -> Self {
        let mut registers = [0; 16];
        registers[INTERRUPT] = 0x3FF;
        registers[5] = 1;
        registers[H_TOTAL] = 0x7FF;
        let mut new = Self {
            registers,
            line: 0,
            odd: false,
            leap: 0,
            began: Edge::default(),
            next: Edge::default(),
            fields: 0,
            v_video: 0,
            shown: (0, false, 0),
            count_per_op: 2,
        };
        new.next = clock.after(new.began, new.length());
        new
    }

    /// It makes a picture. Otherwise there are still lines, as the memory is refreshed at each one (the page says that the line's
    /// length matters for that before it is set up. That it is so while the VI is off is a guess).
    pub(crate) fn on(&self) -> bool {
        self.registers[CONTROL] & 3 != 0
    }

    /// Fields have an odd number of half lines, so the second one begins in the middle of a line.
    fn halves(&self) -> bool {
        self.registers[V_TOTAL] & 1 == 0
    }

    /// How many lines this field has. The even one of two has one more.
    fn lines(&self) -> u32 {
        let half_lines = self.registers[V_TOTAL] + 1;
        if self.odd && self.halves() { half_lines / 2 } else { half_lines.div_ceil(2) }.max(1)
    }

    /// Sets the counter-factor timing override (`2` = stock, `1` = 2x CPU time per VI line, `3`/`4` = slower).
    pub(crate) fn set_count_per_op(&mut self, factor: u32) {
        self.count_per_op = factor.clamp(1, 4);
    }

    /// How many clocks this line has. **Guesses:** the second line of a field is the one that the leap makes longer (the page
    /// says that it is vsync's second line), its pattern begins with the lowest bit, and a value below H_TOTAL, which
    /// the page says has odd effects, changes nothing.
    fn length(&self) -> u64 {
        let usual = self.registers[H_TOTAL] & 0xFFF;
        let mut length = usual;
        if self.line == 1 && self.on() {
            length = length.max(self.leaps(self.leap));
        }
        let base = (u64::from(length) + 1).max(SHORTEST_LINE);
        if self.count_per_op == 2 {
            return base;
        }
        (base * 2 / u64::from(self.count_per_op)).max(SHORTEST_LINE)
    }

    /// Which length the leap pattern has at a place.
    fn leaps(&self, place: u32) -> u32 {
        let both = self.registers[LEAP];
        if self.registers[H_TOTAL] >> 16 >> place & 1 == 0 {
            both >> 16 & 0xFFF
        } else {
            both & 0xFFF
        }
    }

    /// When the next line begins.
    pub(crate) fn next(&self) -> u64 {
        self.next.at
    }

    /// When the next VI-observable line begins in CPU-HLE mode (either `VI_INTR` or `picture_ends`),
    /// avoiding ~263 per-scanline JIT exits per frame while keeping interrupt and frame timing exact.
    pub(crate) fn next_hle(&self, clock: Ratio) -> u64 {
        if !self.on() {
            return self.next.at;
        }
        let mut sim = self.clone();
        let limit = (sim.lines() + 2).min(514);
        for _ in 0..limit {
            let line = sim.begin_line(clock);
            if line.interrupt || line.picture_ends {
                return sim.began.at;
            }
        }
        sim.began.at
    }

    /// How long this line is, in ticks.
    pub(crate) fn line_time(&self) -> u64 {
        self.next.at - self.began.at
    }

    /// Whether the interrupt is at this line. The page describes the odd case: when fields have half a line and the lowest bit is 0,
    /// it comes one line earlier in the odd field, also when that is the last line of the even one.
    fn interrupts(&self) -> bool {
        let wanted = self.registers[INTERRUPT];
        let line = wanted >> 1;
        if !self.halves() || wanted & 1 != 0 {
            return line == self.line;
        }
        match (self.odd, line) {
            (false, 0) => self.line == 0 || self.line + 1 == self.lines(),
            (false, _) => self.line == line,
            (true, 0) => false,
            (true, _) => self.line == line - 1,
        }
    }

    /// The line that the picture ends at, in this field: the end of what it shows, or of the field.
    fn picture_end(&self) -> u32 {
        (self.v_video & 0x3FF) / 2
    }

    /// The next line begins. **Guess:** changes of the lengths of lines and fields count from the next one on.
    pub(crate) fn begin_line(&mut self, clock: Ratio) -> Line {
        let mut now = Line::default();
        let mut begins = false;
        if self.on() {
            let shown = self.picture_end();
            self.line += 1;
            let ends = self.line >= self.lines();
            // Also what ends with the field, or would be past its end
            now.picture_ends = shown == self.line || ends && (shown == 0 || shown > self.line);
            if now.picture_ends {
                self.shown = (self.fields, self.odd, self.v_video);
            }
            if ends {
                self.line = 0;
                self.odd ^= self.halves();
                self.leap = (self.leap + 1) % 5;
                begins = true;
            }
        }
        if begins {
            self.begin_field();
        }
        self.began = self.next;
        self.next = clock.after(self.began, self.length());
        if self.on() {
            now.interrupt = self.interrupts();
            now.reads = self.reads();
        }
        now
    }

    fn begin_field(&mut self) {
        self.fields += 1;
        self.v_video = self.registers[V_VIDEO];
    }

    /// What it reads for this line: as many bytes as are shown, scaled.
    fn reads(&self) -> Option<(u32, u32)> {
        let first = (self.v_video >> 16) / 2;
        let row = self.line.checked_sub(first).filter(|_| self.line < self.picture_end())?;
        let (start, end) = (self.registers[H_VIDEO] >> 16, self.registers[H_VIDEO] & 0x3FF);
        let size = if self.registers[CONTROL] & 3 == 3 { 4 } else { 2 };
        let dots = end.saturating_sub(start) * (self.registers[X_SCALE] & 0xFFF) / 1024;
        let scale = self.registers[Y_SCALE];
        let from = ((scale >> 16 & 0x3FF) + row * (scale & 0xFFF)) >> 10;
        let address = self.registers[ORIGIN] + from * self.registers[WIDTH] * size;
        (dots > 0).then_some((address, dots * size))
    }

    pub(crate) fn read(&self, register: usize) -> u32 {
        match register {
            CURRENT if self.on() => self.line << 1 | u32::from(self.odd),
            CURRENT => 0,
            _ => self.registers[register],
        }
    }

    /// Writes a register. The interrupt, which a write to VI_V_CURRENT clears, is the MI's. The VI begins a new
    /// field as it is turned on (a guess). It says whether it was turned on or off.
    pub(crate) fn write(&mut self, register: usize, value: u32) -> bool {
        let on = self.on();
        self.registers[register] = value & WRITABLE[register];
        let changed = on != self.on();
        if changed {
            (self.line, self.odd) = (0, false);
            if self.on() {
                self.begin_field();
            }
        }
        changed
    }

    /// What [`crate::parts::Rdp::picture`] gets. **VI_V_VIDEO is as it was when the field began, as the page says. All
    /// others are as they are now,** which is when the picture ends. They are used for all of its lines (a guess).
    /// It comes with the number of the field. Both are those of the last picture that ended.
    pub(crate) fn for_picture(&self) -> ([u32; 14], u64) {
        let (field, odd, v_video) = self.shown;
        let mut registers = std::array::from_fn(|register| self.registers[register]);
        registers[CURRENT] = odd.into();
        registers[V_VIDEO] = v_video;
        (registers, field)
    }

    /// How many fields there are in a second, as a fraction.
    pub(crate) fn rate(&self, region: Region) -> (u64, u64) {
        let (hertz, parts) = region.clock().hertz();
        if !self.on() {
            return (hertz, parts * region.usual_field());
        }
        // In ten fields. Fields with half a line are so long on average, also where one line is shorter.
        let usual = u64::from(self.registers[H_TOTAL] & 0xFFF);
        let line = (usual + 1).max(SHORTEST_LINE);
        let half_lines = u64::from(self.registers[V_TOTAL]) + 1;
        let half_lines =
            if self.halves() { half_lines } else { half_lines.next_multiple_of(2) }.max(2);
        let leaps: u64 = (0..5)
            .map(|place| u64::from(self.leaps(place)).saturating_sub(usual))
            .map(|more| (usual + 1 + more).max(SHORTEST_LINE) - line)
            .sum();
        let leaps = if self.lines() > 1 { leaps } else { 0 };
        (hertz * 10, parts * (5 * half_lines * line + 2 * leaps))
    }

    /// Whether it can be like this at this time.
    pub(crate) fn is_sane(&self, now: u64, clock: Ratio) -> bool {
        let written = (0..16).all(|r| self.registers[r] & !WRITABLE[r] == 0);
        written
            && self.line < 0x200
            && (self.on() || (self.line == 0 && !self.odd))
            && self.leap < 5
            && clock.has(self.began)
            && clock.has(self.next)
            && self.began.at <= now
            && self.next.at > now
            && self.next.at - self.began.at < crate::time::TICKS / 1000
            && self.fields <= now
            && self.shown.0 <= self.fields
            && (self.v_video | self.shown.2) & !WRITABLE[V_VIDEO] == 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NTSC: Ratio = Region::Ntsc.clock();

    /// A VI with a usual picture.
    fn vi(half_lines: u32, h_total: u32, leap: u32) -> Vi {
        let mut vi = Vi::new(NTSC);
        vi.write(V_TOTAL, half_lines);
        vi.write(H_TOTAL, h_total);
        vi.write(LEAP, leap);
        vi.write(INTERRUPT, 2);
        vi.write(V_VIDEO, 0x0025_01FF);
        vi.write(CONTROL, 2);
        vi
    }

    /// All lines of a number of fields, as they are read.
    fn lines(vi: &mut Vi, fields: u64) -> Vec<(u32, Line)> {
        let end = vi.fields + fields;
        let mut all = vec![(vi.read(CURRENT), Line::default())];
        loop {
            let line = vi.begin_line(NTSC);
            if vi.fields == end {
                return all;
            }
            all.push((vi.read(CURRENT), line));
        }
    }

    #[test]
    fn the_line_counter_goes_as_the_page_says_with_and_without_half_lines() {
        let count =
            |total| -> Vec<u32> { lines(&mut vi(total, 3093, 0), 2).iter().map(|l| l.0).collect() };
        let even: Vec<u32> = (0..=0x20C).step_by(2).collect();
        let odd: Vec<u32> = (1..=0x20B).step_by(2).collect();
        assert_eq!(count(525), [&even[..], &even].concat());
        assert_eq!(count(524), [&even[..], &odd].concat());
    }

    #[test]
    fn the_interrupt_comes_where_the_page_says_also_where_it_is_a_line_early() {
        let at = |total, wanted| -> Vec<u32> {
            let mut vi = vi(total, 3093, 0);
            vi.write(INTERRUPT, wanted);
            lines(&mut vi, 2);
            lines(&mut vi, 2).into_iter().filter(|l| l.1.interrupt).map(|l| l.0).collect()
        };
        // Without half lines, the lowest bit does not count
        assert_eq!([at(525, 2), at(525, 3)], [[2, 2], [2, 2]]);
        assert_eq!(at(524, 15), [14, 15]);
        assert_eq!(at(524, 14), [14, 13]);
        assert_eq!(at(525, 0x3FF), []);
    }

    #[test]
    fn both_interrupts_for_line_0_are_in_the_even_field() {
        let mut vi = vi(524, 3093, 0);
        vi.write(INTERRUPT, 0);
        let mut found = Vec::new();
        for _ in 0..525 * 2 {
            if vi.begin_line(NTSC).interrupt {
                found.push(vi.read(CURRENT));
            }
        }
        assert_eq!(found, [524, 0, 524, 0]);
    }

    #[test]
    fn a_field_takes_as_long_as_its_rate_says() {
        for (region, total, h_total, leap) in [
            (Region::Ntsc, 525, 3093, 0x0C15_0C15),
            (Region::Ntsc, 524, 3093, 0x0C15_0C15),
            (Region::Pal, 625, 0x0015_0C69, 0x0C6E_0C6F),
            (Region::Pal, 624, 0x0015_0C69, 0x0C6E_0C6F),
            (Region::Mpal, 525, 3089, 0),
            (Region::Ntsc, 0, 0, 0x0FFF_0FFF),
            (Region::Ntsc, 1023, 0xFFF, 0),
        ] {
            let mut vi = vi(total, h_total, leap);
            let mut next_field = || {
                let field = vi.fields;
                while vi.fields == field {
                    vi.begin_line(region.clock());
                }
                vi.began.at
            };
            let start = next_field();
            let seen = u128::from((0..10).map(|_| next_field()).last().unwrap() - start);
            let (rate, parts) = vi.rate(region);
            let ten = u128::from(crate::time::TICKS) * 10 * u128::from(parts) / u128::from(rate);
            assert!(seen.abs_diff(ten) <= 2, "{region:?} {total}: {seen} {ten}");
        }
    }

    #[test]
    fn the_usual_rates_are_those_of_the_regions() {
        let rate = |region, total, h, leap| {
            let (a, b) = vi(total, h, leap).rate(region);
            a as f64 / b as f64
        };
        assert!((rate(Region::Ntsc, 524, 3093, 0) - 59.94).abs() < 0.01);
        assert!((rate(Region::Pal, 624, 0x0015_0C69, 0x0C6E_0C6F) - 50.0).abs() < 0.001);
        let off = Vi::new(NTSC).rate(Region::Pal);
        assert!((off.0 as f64 / off.1 as f64 - 49.92).abs() < 0.01);
    }

    #[test]
    fn the_picture_ends_once_in_each_field_where_it_is_said_to() {
        for (v_video, line) in [(0x0025_01FF, 255), (0x0025_0000, 0), (0x0025_03FF, 0)] {
            let mut vi = vi(525, 3093, 0);
            vi.write(V_VIDEO, v_video);
            lines(&mut vi, 1);
            let ends: Vec<u32> = (0..263 * 3)
                .filter_map(|_| vi.begin_line(NTSC).picture_ends.then_some(vi.line))
                .collect();
            assert_eq!(ends, [line; 3], "{v_video:x}");
        }
    }

    #[test]
    fn the_start_and_end_of_the_picture_are_those_from_when_the_field_began() {
        let mut vi = vi(525, 3093, 0);
        let mut picture = |v_video, origin| {
            vi.begin_line(NTSC);
            vi.write(V_VIDEO, v_video);
            vi.write(ORIGIN, origin);
            assert_eq!(vi.read(V_VIDEO), v_video);
            while !vi.begin_line(NTSC).picture_ends {}
            let (registers, field) = vi.for_picture();
            // Where the picture ended is in the same field, so that the next one begins before the next picture
            while vi.line != 1 {
                vi.begin_line(NTSC);
            }
            (registers[V_VIDEO], registers[ORIGIN], field)
        };
        assert_eq!(picture(0x0030_0100, 0x1230), (0x0025_01FF, 0x1230, 1));
        assert_eq!(picture(0x0030_0120, 0x1238), (0x0030_0100, 0x1238, 2));
        // Also when the field's end is the picture's
        assert_eq!(picture(0x0030_0000, 0), (0x0030_0120, 0, 3));
        assert_eq!(picture(0x0030_0120, 0), (0x0030_0000, 0, 4));
        assert_eq!(picture(0x0030_0120, 0), (0x0030_0120, 0, 5));
    }

    #[test]
    fn a_vi_that_is_off_has_no_line_and_no_interrupt() {
        let mut vi = vi(525, 3093, 0);
        (0..10).for_each(|_| _ = vi.begin_line(NTSC));
        assert!(vi.write(CONTROL, 0));
        assert!(!vi.write(INTERRUPT, 0));
        assert!((0..1000).all(|_| vi.begin_line(NTSC) == Line::default()));
        assert_eq!((vi.read(CURRENT), vi.fields), (0, 1));
    }

    #[test]
    fn next_hle_lands_on_exact_interrupt_and_picture_end_ticks() {
        let mut vi = vi(525, 3093, 0);
        vi.write(INTERRUPT, 0x0200);
        let mut expected = vi.clone();
        // Step through 4 full fields verifying next_hle() always matches the next interrupt or picture_ends.
        for _ in 0..10 {
            let target = vi.next_hle(NTSC);
            let hit_at = loop {
                let line = expected.begin_line(NTSC);
                if line.interrupt || line.picture_ends {
                    break expected.began.at;
                }
            };
            assert_eq!(target, hit_at);
            while vi.next() <= target {
                vi.begin_line(NTSC);
            }
            assert_eq!(vi, expected);
        }
    }
}
