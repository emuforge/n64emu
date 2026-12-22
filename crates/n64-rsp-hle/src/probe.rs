//! **Display lists of our own, run by a game's own microcode (developer diagnostics).**
//!
//! What a microcode does is learnt by watching what comes out for what goes in. `n64emu-dev --gfx-probe FILE` waits until a game starts a
//! graphics task with a given microcode, gives it a display list from the file in place of the game's, and prints the RDP commands that the
//! exact RSP makes of it, beside those of [`crate::RspHle`]. A case without bytes leaves the game its own display list; the RDP commands
//! shown are then the game's, and are not for publishing.
//!
//! ```text
//! ucode S2DEX        # a part of the banner, or the hash of the code (`code_hash`, 8 hex digits)
//! area 0x700000      # where in RDRAM the case is put (the default). Its display list starts here
//! case a name
//! @0 0A00000000700100 DF00000000000000
//! @0x100 00000500
//! ```

use std::fmt::Write as _;

/// One display list with its data.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Case {
    /// The name in the file.
    pub name: String,
    /// What is put in RDRAM: offsets in the area, and bytes.
    pub writes: Vec<(u32, Vec<u8>)>,
}

/// The cases of a file, and what came out for those that have run.
#[derive(Clone, Debug, Default)]
pub struct GfxProbe {
    ucode: String,
    area: u32,
    cases: Vec<Case>,
    next: usize,
    out: String,
}

impl GfxProbe {
    /// Reads a probe file.
    ///
    /// # Errors
    /// When a line is not in the format above, with its number.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut probe = Self { area: 0x70_0000, ..Self::default() };
        for (n, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap_or_default().trim();
            let wrong = || format!("probe line {}: {line}", n + 1);
            let number = |t: &str| {
                t.strip_prefix("0x")
                    .map_or_else(|| t.parse().ok(), |h| u32::from_str_radix(h, 16).ok())
            };
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix('@') {
                let (at, hex) = rest.split_once(' ').ok_or_else(wrong)?;
                let hex: String = hex.split_whitespace().collect();
                let bytes: Option<Vec<u8>> = (hex.is_ascii() && hex.len().is_multiple_of(2))
                    .then(|| {
                        (0..hex.len())
                            .step_by(2)
                            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).ok())
                            .collect()
                    })
                    .flatten();
                let case = probe.cases.last_mut().ok_or_else(wrong)?;
                case.writes.push((number(at).ok_or_else(wrong)?, bytes.ok_or_else(wrong)?));
            } else if let Some(rest) = line.strip_prefix("case ") {
                probe.cases.push(Case { name: rest.into(), writes: Vec::new() });
            } else if let Some(rest) = line.strip_prefix("ucode ") {
                probe.ucode = rest.into();
            } else if let Some(rest) = line.strip_prefix("area ") {
                probe.area = number(rest).ok_or_else(wrong)?;
            } else {
                return Err(wrong());
            }
        }
        Ok(probe)
    }

    /// The next case for a task with this microcode, and where in RDRAM the area is.
    pub fn next(&mut self, banner: &str, code_hash: u32) -> Option<(u32, Case)> {
        let hash = format!("{code_hash:08x}");
        if self.ucode.is_empty() || !(banner.contains(&self.ucode) || self.ucode == hash) {
            return None;
        }
        let case = self.cases.get(self.next)?.clone();
        self.next += 1;
        Some((self.area, case))
    }

    /// Notes what came out for the case that ran last.
    pub fn record(&mut self, lle: (&[u64], &[u8]), hle: Option<(&[u64], &[u8])>) {
        let Some(case) = self.next.checked_sub(1).and_then(|n| self.cases.get(n)) else { return };
        let _ = writeln!(self.out, "probe {} {}", self.next - 1, case.name);
        for (who, stream) in [("lle", Some(lle)), ("hle", hle)] {
            let Some((words, lens)) = stream else {
                let _ = writeln!(self.out, "{who} fallback");
                continue;
            };
            let mut at = 0;
            for &len in lens {
                let _ = write!(self.out, "{who}");
                for word in words.iter().skip(at).take(usize::from(len)) {
                    let _ = write!(self.out, " {word:016x}");
                }
                self.out.push('\n');
                at += usize::from(len);
            }
        }
    }

    /// Everything that came out, and how many cases have not run.
    #[must_use]
    pub fn report(&self) -> String {
        format!("{}probe_left {}\n", self.out, self.cases.len() - self.next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_probe_file_gives_its_cases_only_to_its_microcode() {
        let text = "ucode S2DEX\narea 0x600000\ncase one # first\n@0 DF000000 00000000\n@0x10 0102\ncase two\n@8 FF\n";
        let mut probe = GfxProbe::parse(text).expect("the file is right");
        assert_eq!(probe.next("RSP Gfx ucode F3DEX", 1), None);
        let (area, case) = probe.next("RSP Gfx ucode S2DEX", 1).expect("the first case");
        assert_eq!((area, case.name.as_str()), (0x60_0000, "one"));
        assert_eq!(case.writes, [(0, vec![0xDF, 0, 0, 0, 0, 0, 0, 0]), (0x10, vec![1, 2])]);
        probe.record((&[0xE900_0000_0000_0000], &[1]), None);
        assert_eq!(
            probe.report(),
            "probe 0 one\nlle e900000000000000\nhle fallback\nprobe_left 1\n"
        );
        assert!(GfxProbe::parse("case x\n@0 0").is_err());
    }
}
