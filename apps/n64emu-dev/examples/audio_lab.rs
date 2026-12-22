//! **For developers: the audio HLE beside the RSP, one command at a time.**
//!
//! It runs a game to a frame, finds its audio tasks in RDRAM, and gives lists of commands to an RSP of its own, which runs the game's
//! microcode as it is. What is compared is DMEM and RDRAM after each command: inputs and outputs, and nothing of the program.
//! It prints addresses, counts and differences, and no data of the game.
//!
//! - `tasks`: the tasks in RDRAM at each frame, and how many there are of each command.
//! - `each`: each command of the game's own lists. `eachv` prints each one that differs.
//! - `made`: random commands with random data, 4,000 of them. `madev` prints each one that differs.

use std::collections::BTreeMap;
use std::process::ExitCode;

use n64_rsp_hle::audio::AudioState;
use n64_rsp_hle::{HleBus, OsTask, RspHle, UcodeKind};
use n64emu_core::{Console, Options, Pad};

/// RDRAM of the lab: the game's 8 MB, and as much again for lists and data of our own.
const LAB: u32 = 0x0080_0000;

/// `A_SETLOOP`, which all microcodes have, and which changes nothing that is compared. Command 0 is not one that does nothing in all.
const QUIET: u64 = 0x0F00_0000_0000_0000;

#[derive(Clone)]
struct Ram(Vec<u8>);

impl Ram {
    fn copy(&self, at: u32, to: &mut [u8]) {
        for (i, b) in to.iter_mut().enumerate() {
            *b = self.0.get((at as usize & 0xFF_FFFF) + i).copied().unwrap_or(0);
        }
    }
    fn put(&mut self, at: u32, from: &[u8]) {
        for (i, b) in from.iter().enumerate() {
            if let Some(to) = self.0.get_mut((at as usize & 0xFF_FFFF) + i) {
                *to = *b;
            }
        }
    }
}

impl n64_rsp::Bus for Ram {
    fn dma_time(&mut self, _: u64, _: u32, bytes: usize, _: bool) -> u32 {
        n64_rsp::row_cycles(bytes)
    }
    fn dma_read(&mut self, _: u64, address: u32, data: &mut [u8]) {
        self.copy(address, data);
    }
    fn dma_write(&mut self, _: u64, address: u32, data: &[u8]) {
        self.put(address, data);
    }
    fn read_dpc(&mut self, _: u64, _: u8) -> u32 {
        0
    }
    fn write_dpc(&mut self, _: u64, _: u8, _: u32, _: &[u8; 4096]) {}
    fn set_interrupt(&mut self, _: u64, _: bool) {}
}

impl HleBus for Ram {
    fn rdram_read(&mut self, addr: u32, dst: &mut [u8]) {
        self.copy(addr, dst);
    }
    fn rdram_write(&mut self, addr: u32, src: &[u8]) {
        self.put(addr, src);
    }
    fn emit_rdp(&mut self, _: &[u64]) {}
    fn rdp_full_sync(&mut self) {}
}

fn words(task: &OsTask) -> [u32; 16] {
    [
        task.task_type,
        task.flags,
        task.ucode_boot,
        task.ucode_boot_size,
        task.ucode,
        task.ucode_size,
        task.ucode_data,
        task.ucode_data_size,
        task.dram_stack,
        task.dram_stack_size,
        task.output_buff,
        task.output_buff_size,
        task.data_ptr,
        task.data_size,
        task.yield_data_ptr,
        task.yield_data_size,
    ]
}

/// Runs a task on an RSP of its own. Gives DMEM at its end and the cycles, or nothing if it does not end.
fn lle(ram: &mut Ram, task: &OsTask, dmem: &[u8; 4096]) -> Option<([u8; 4096], u64)> {
    let mut rsp = n64_rsp::Rsp::new();
    let mut at = 1u64;
    for (i, w) in dmem.as_chunks::<4>().0.iter().enumerate() {
        rsp.write(at, 0x0400_0000 + i as u32 * 4, u32::from_be_bytes(*w), ram);
        at += 1;
    }
    let mut boot = [0u8; 4096];
    ram.copy(task.ucode_boot, &mut boot[..(task.ucode_boot_size as usize).clamp(8, 4096)]);
    for (i, w) in boot.as_chunks::<4>().0.iter().enumerate() {
        rsp.write(at, 0x0400_1000 + i as u32 * 4, u32::from_be_bytes(*w), ram);
        at += 1;
    }
    for (i, w) in words(task).iter().enumerate() {
        rsp.write(at, 0x0400_0FC0 + i as u32 * 4, *w, ram);
        at += 1;
    }
    rsp.write(at, 0x0408_0000, 0, ram);
    let start = at;
    rsp.write(at, 0x0404_0010, 0b101, ram);
    while rsp.status() & 1 == 0 {
        at += 500;
        rsp.run_to(at, ram);
        if at > start + 1_000_000 {
            return None;
        }
    }
    let mut out = [0u8; 4096];
    for (i, w) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *w = rsp.read(at + 1, 0x0400_0000 + i as u32 * 4, ram).to_be_bytes();
    }
    Some((out, at - start))
}

/// Tasks of type 2 that lie in RDRAM as `osSpTaskLoad` was given them.
fn find_tasks(memory: &[u8]) -> Vec<OsTask> {
    let mut found: Vec<OsTask> = Vec::new();
    let ram = |v: u32| (0x8000_0000..0x8080_0000).contains(&v) || (0x400..0x80_0000).contains(&v);
    for at in (0..memory.len() - 64).step_by(8) {
        if memory[at..at + 4] != [0, 0, 0, 2] {
            continue;
        }
        let raw: &[u8; 64] = memory[at..at + 64].try_into().unwrap();
        let mut t = OsTask::from_bytes(raw);
        if t.flags > 0xFF
            || !ram(t.ucode_boot)
            || t.ucode_boot_size == 0
            || t.ucode_boot_size > 0x1000
            || !ram(t.ucode)
            || !ram(t.ucode_data)
            || !ram(t.data_ptr)
            || t.data_size < 8
            || t.data_size > 0x10000
            || !t.data_size.is_multiple_of(8)
        {
            continue;
        }
        for p in [
            &mut t.ucode_boot,
            &mut t.ucode,
            &mut t.ucode_data,
            &mut t.dram_stack,
            &mut t.output_buff,
            &mut t.data_ptr,
            &mut t.yield_data_ptr,
        ] {
            *p &= 0x00FF_FFFF;
        }
        if !found.contains(&t) {
            found.push(t);
        }
    }
    found
}

#[derive(Clone)]
struct Lab {
    ram: Ram,
    task: OsTask,
    kind: UcodeKind,
    /// Where the microcode has the commands' DMEM address 0.
    base: usize,
    /// Up to where the commands' addresses are the microcode's own: its data, and the table of `A_LOADADPCM`.
    low: usize,
}

impl Lab {
    fn list(&self, commands: &[u64]) -> (Ram, OsTask) {
        let mut ram = self.ram.clone();
        let mut task = self.task;
        task.data_ptr = LAB + 0x40_0000;
        task.data_size = commands.len() as u32 * 8;
        for (i, c) in commands.iter().enumerate() {
            ram.put(task.data_ptr + i as u32 * 8, &c.to_be_bytes());
        }
        (ram, task)
    }
    fn commands(&self) -> Vec<u64> {
        (0..self.task.data_size / 8)
            .map(|i| {
                let mut b = [0; 8];
                self.ram.copy(self.task.data_ptr + i * 8, &mut b);
                u64::from_be_bytes(b)
            })
            .collect()
    }
}

/// `each`: every command of the game's own list, from the RSP's own state before it, so that no difference comes from another command.
fn each(lab: &Lab, totals: &mut BTreeMap<u8, Tally>, verbose: bool) {
    let commands = lab.commands();
    let zero = [0u8; 4096];
    // DMEM as a list with a quiet command leaves it
    let (mut ram0, task) = lab.list(&[QUIET]);
    let Some((start, _)) = lle(&mut ram0, &task, &zero) else { return };
    let mut before = (start, ram0);
    for n in 1..=commands.len() {
        let (mut after_ram, task) = lab.list(&commands[..n]);
        let Some((after, _)) = lle(&mut after_ram, &task, &zero) else {
            println!("prefix {n} does not end");
            return;
        };
        // The HLE runs what is before this command for its registers alone, then gets the RSP's memories
        let mut state = AudioState::default();
        let (mut ram, _) = lab.list(&[]);
        if !state.prepare(&lab.task, &mut ram) {
            println!("no filter in the microcode's data");
            return;
        }
        for c in &commands[..n - 1] {
            state.step(lab.kind, *c, &mut ram);
        }
        state.scratch_mut()[..4096 - lab.base].copy_from_slice(&before.0[lab.base..]);
        ram.0[..LAB as usize].copy_from_slice(&before.1.0[..LAB as usize]);
        state.step(lab.kind, commands[n - 1], &mut ram);
        let op = (commands[n - 1] >> 56) as u8;
        let tally = totals.entry(op).or_default();
        tally.runs += 1;
        // What is higher up is the microcode's own, for the states; where the commands' address 0 is DMEM's, also what is below
        let (low, end) = (lab.low, if lab.base == 0 { 0xF80 } else { 0x9D0 });
        let dmem_bad =
            differs(&after[lab.base + low..lab.base + end], &state.scratch()[low..end], low);
        let ram_bad = differs(&after_ram.0[..LAB as usize], &ram.0[..LAB as usize], 0);
        tally.add(dmem_bad, ram_bad);
        if verbose && dmem_bad.0 + ram_bad.0 > 0 {
            println!(
                "at {n} command {:016x} dmem {} max {} first {:x} rdram {} max {} first {:x}",
                commands[n - 1],
                dmem_bad.0,
                dmem_bad.1,
                dmem_bad.2,
                ram_bad.0,
                ram_bad.1,
                ram_bad.2
            );
        }
        before = (after, after_ram);
    }
}

#[derive(Default)]
struct Tally {
    runs: usize,
    differ: usize,
    samples: usize,
    dmem_max: i32,
    ram_words: usize,
    ram_max: i32,
}

/// Numbers for made-up commands.
struct Made(u64);

impl Made {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 >> 16
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    /// A place in DMEM, most often a multiple of 16.
    fn place(&mut self, n: u64) -> u64 {
        let at = 0x20 + self.below(n / 16) * 16;
        if self.below(4) == 0 { at + self.below(8) * 2 } else { at }
    }
    fn count(&mut self) -> u64 {
        if self.below(4) == 0 { 2 + self.below(0x80) * 2 } else { 0x20 + self.below(12) * 0x20 }
    }
}

/// `made`: commands of our own with data of our own, each on DMEM and RDRAM full of random numbers.
fn made(lab: &Lab, runs: usize, verbose: bool) {
    use UcodeKind::{
        AudioAbi1, AudioAbi1Linear, AudioAbi2, AudioAbi2Surround, AudioEad, AudioEad1080,
        AudioEadEarly, AudioEadMiddle,
    };
    let mut m = Made(0x9E37_79B9_7F4A_7C15);
    let mut totals: BTreeMap<u8, Tally> = BTreeMap::new();
    let n_audio = matches!(lab.kind, AudioAbi2 | AudioAbi2Surround);
    let ead = matches!(lab.kind, AudioEad | AudioEad1080 | AudioEadMiddle | AudioEadEarly);
    let ops: &[u64] = match lab.kind {
        AudioAbi1 | AudioAbi1Linear => &[1, 2, 3, 4, 5, 6, 0xA, 0xC, 0xD, 0xE],
        AudioAbi2 | AudioAbi2Surround => &[1, 2, 3, 4, 5, 6, 0xA, 0xC, 0xD, 0xE],
        _ => &[1, 2, 4, 5, 6, 7, 9, 0xA, 0xC, 0xD, 0xE, 0x11, 0x13, 0x14, 0x15],
    };
    let low = lab.low as u64;
    for run in 0..runs {
        let op = ops[run % ops.len()];
        let mut dmem = [0u8; 4096];
        for w in dmem.as_chunks_mut::<2>().0 {
            let shift = m.below(4);
            *w = ((m.next() as i16) >> shift).to_be_bytes();
        }
        let data = u64::from(LAB) + 0x1000;
        let far = data + 0x1000 + m.below(32) * if m.below(4) == 0 { 2 } else { 8 };
        let (state, table) = (data + 0x2000, data + 0x3000);
        let at = |v: u64| v + low;
        let (a, b) = (at(m.place(0x180)), at(m.place(0x180) + 0x400));
        let (c, d, e) = (at(m.place(0x80) + 0x200), at(0x5B0 + m.place(0x60)), at(0x700));
        let n = m.count().min(0x180);
        // Only these have their places at other addresses than multiples of 16 in games
        let (a, b, d, n) = match op {
            // Five buffers that do not lie over each other
            3 | 0x13 => (at(m.place(0x80)), at(m.place(0x60) + 0x400), d, n.min(0xC0)),
            _ => (a, b, d, n),
        };
        let (a, b, c, d) = match op {
            2 | 0xA => (a, b, c, d),
            1 | 5 => (a, b & !15, c, d),
            _ => (a & !15, b & !15, c & !15, d & !15),
        };
        let r = |m: &mut Made| m.next() & 0xFFFF;
        let init = u64::from(m.below(3) == 0);
        let mut list: Vec<u64> = Vec::new();
        let load = 0x0B00_0000_0000_0000;
        list.push(load | 0x80 << 32 | table);
        if !n_audio {
            list.push(0x0800_0000_0000_0000 | a << 32 | b << 16 | n);
        }
        let ramp = |m: &mut Made, factor: bool| match (factor, m.below(5)) {
            (_, 0) => 0x1_0000,
            (true, _) => 0xC000 + m.below(0x8000),
            (false, 1) => 0,
            (false, _) => (m.below(0x800_0000) as i64 - 0x400_0000) as u64 & 0xFFFF_FFFF,
        };
        let command = match (op, n_audio) {
            (1, false) => {
                let flags = init
                    | if m.below(4) == 0 { 2 } else { 0 }
                    | if ead && m.below(3) == 0 { 4 } else { 0 };
                list.push(0x0F00_0000_0000_0000 | (data + 0x2800));
                flags << 48 | state
            }
            (1, true) => {
                list.push(0x0F00_0000_0000_0000 | (data + 0x2800));
                let flags = init | if m.below(4) == 0 { 2 } else { 0 };
                state << 32 | flags << 28 | (n / 32 * 32).max(32) << 16 | m.below(16) << 12 | 0x300
            }
            (2, _) => a << 32 | n,
            (3, false) => {
                list.push(0x0808_0000_0000_0000 | c << 32 | d << 16 | e);
                for flags in [6u64, 4] {
                    list.push(0x0900_0000_0000_0000 | flags << 48 | (r(&mut m) >> 1) << 32);
                }
                for flags in [2u64, 0] {
                    let rate = ramp(&mut m, lab.kind == AudioAbi1);
                    list.push(0x0900_0000_0000_0000 | flags << 48 | (r(&mut m) >> 1) << 32 | rate);
                }
                list.push(0x0908_0000_0000_0000 | r(&mut m) << 32 | r(&mut m));
                (init | m.below(2) << 3) << 48 | state
            }
            (3, true) => {
                list.push(
                    0x0906_0000_0000_0000 | (r(&mut m) >> 1) << 32 | r(&mut m) << 16 | r(&mut m),
                );
                for flags in [0u64, 4] {
                    list.push(
                        0x0900_0000_0000_0000
                            | flags << 48
                            | (r(&mut m) >> 1) << 32
                            | ramp(&mut m, false),
                    );
                }
                init << 48 | (r(&mut m) >> 1) << 32 | state
            }
            (4 | 6, false) if !ead => far,
            (4 | 6, true) => n << 44 | a << 32 | far,
            (5, false) => (init | m.below(2) << 1) << 48 | m.below(0xC000) << 32 | state,
            (5, true) => {
                state << 32
                    | m.below(4) << 30
                    | m.below(0xC000) << 14
                    | (0x300 + m.below(32)) << 2
                    | m.below(2)
            }
            (0xA, _) => a << 32 | b << 16 | n,
            (0xC, false) if ead => (n / 16) << 48 | r(&mut m) << 32 | a << 16 | b,
            (0xC, _) => r(&mut m) << 32 | a << 16 | b,
            (0xD, false) if ead => (n / 16) << 48 | b << 32 | a << 16 | c,
            (0xD, _) => a << 16 | c,
            (0xE, false) if ead => r(&mut m) << 48 & 0xFF_0000_0000_0000 | n << 32 | a << 16,
            (0xE, false) => init << 48 | r(&mut m) << 32 | state,
            (0xE, true) => init << 48 | r(&mut m) << 32 | state,
            (4, _) => (n / 16) << 48 | a << 16 | b,
            (6, _) => m.below(0xC000) << 32 | r(&mut m),
            (7, _) if matches!(lab.kind, AudioEadEarly | AudioEadMiddle) => data & 0xFF_FFFF,
            (7, _) => {
                list.push(0x0702_0000_0000_0000 | n << 32 | table);
                init << 48 | a << 32 | state
            }
            (9, _) => (1 + m.below(3)) << 48 | a << 32 | b << 16,
            (0x11, _) => (n / 4) << 32 | a << 16 | b,
            (0x13, _) => {
                list.push(
                    0x1200_0000_0000_0000
                        | r(&mut m) << 48 & 0xFF_0000_0000_0000
                        | r(&mut m) << 32
                        | r(&mut m) << 16 >> 3 << 3
                        | r(&mut m) >> 4,
                );
                list.push(0x1600_0000_0000_0000 | r(&mut m) << 16 | r(&mut m));
                (a >> 4) << 48
                    | (n / 2) << 40
                    | (m.next() & 0x33) << 32
                    | (b >> 4) << 24
                    | (c >> 4) << 16
                    | (d >> 4) << 8
                    | e >> 4
            }
            (0x14 | 0x15, _) => (n / 16) << 48 | a << 32 | far,
            _ => continue,
        };
        let command = op << 56 | command;
        if op == 1 {
            // Headers with one of the four predictors that are loaded
            let (from, step) = if n_audio {
                (command as usize >> 12 & 0xF, 9)
            } else {
                (a as usize, if command >> 48 & 4 == 0 { 9 } else { 5 })
            };
            for i in 0..14 {
                dmem[lab.base + from + i * step] = ((m.below(16) << 4) | m.below(4)) as u8;
            }
        }
        list.push(command);

        let mut fill = lab.clone();
        for at in 0..0x4000u32 / 2 {
            let shift = if at >= 0x1800 { 3 } else { m.below(4) };
            let v = (m.next() as i16) >> shift;
            fill.ram.put(LAB + 0x1000 + at * 2, &v.to_be_bytes());
        }
        if op == 5 {
            // What was left of the input is an even number of bytes, up to 14
            fill.ram.put(state as u32 + 10, &[0, (m.below(8) * 2) as u8]);
        }
        let Some((start, _)) = ({
            let (mut ram, task) = fill.list(&[QUIET]);
            lle(&mut ram, &task, &dmem)
        }) else {
            return;
        };
        let (mut ram, task) = fill.list(&list);
        let Some((after, _)) = lle(&mut ram, &task, &dmem) else {
            println!("op {op:x} {command:016x} does not end");
            continue;
        };
        let (mut ours, _) = fill.list(&list);
        let mut state = AudioState::default();
        if !state.prepare(&lab.task, &mut ours) {
            println!("no filter in the microcode's data");
            return;
        }
        state.scratch_mut()[..4096 - lab.base].copy_from_slice(&start[lab.base..]);
        for c in &list {
            state.step(lab.kind, *c, &mut ours);
        }
        let tally = totals.entry(op as u8).or_default();
        tally.runs += 1;
        let (low, end) = (low as usize, if lab.base == 0 { 0xF80 } else { 0x9D0 });
        let dm = differs(&after[lab.base + low..lab.base + end], &state.scratch()[low..end], low);
        let window = LAB as usize..LAB as usize + 0x8000;
        let rd = differs(&ram.0[window.clone()], &ours.0[window], 0);
        tally.add(dm, rd);
        if verbose && dm.0 + rd.0 > 0 {
            println!(
                "{command:016x} a {a:x} b {b:x} c {c:x} d {d:x} e {e:x} n {n:x} dmem {dm:x?} rdram {rd:x?}"
            );
        }
    }
    print_totals(&totals);
}

/// How many numbers of 16 bits differ, by how much at most, and where the first one is.
fn differs(a: &[u8], b: &[u8], from: usize) -> (usize, i32, usize) {
    let mut bad = (0, 0, usize::MAX);
    for (i, (x, y)) in a.as_chunks::<2>().0.iter().zip(b.as_chunks::<2>().0).enumerate() {
        if x != y {
            let d = i32::from(i16::from_be_bytes(*x)) - i32::from(i16::from_be_bytes(*y));
            bad = (bad.0 + 1, bad.1.max(d.abs()), bad.2.min(from + i * 2));
        }
    }
    bad
}

impl Tally {
    fn add(&mut self, dmem: (usize, i32, usize), rdram: (usize, i32, usize)) {
        self.differ += usize::from(dmem.0 + rdram.0 > 0);
        self.samples += dmem.0;
        self.dmem_max = self.dmem_max.max(dmem.1);
        self.ram_words += rdram.0;
        self.ram_max = self.ram_max.max(rdram.1);
    }
}

fn print_totals(totals: &BTreeMap<u8, Tally>) {
    for (op, t) in totals {
        println!(
            "op {op:02x} runs {} differ {} dmem_samples {} max {} rdram_words {} max {}",
            t.runs, t.differ, t.samples, t.dmem_max, t.ram_words, t.ram_max
        );
    }
}

/// Where the commands' DMEM address 0 is, found with a pattern of our own.
fn find_base(lab: &Lab) -> Option<usize> {
    let pattern: Vec<u8> = (0..64u32).map(|i| (i * 37 + 11) as u8).collect();
    let data = LAB + 0x1000;
    let lists: [&[u64]; 3] = [
        &[0x0800_0100_0100_0040, 0x0400_0000_0000_0000 | u64::from(data)],
        &[0x0404_0100_0000_0000 | u64::from(data)],
        &[0x1404_0100_0000_0000 | u64::from(data)],
    ];
    for list in lists {
        let (mut ram, task) = lab.list(list);
        ram.put(data, &pattern);
        if let Some((dmem, _)) = lle(&mut ram, &task, &[0; 4096])
            && let Some(at) = dmem.windows(64).position(|w| w == pattern)
        {
            return at.checked_sub(0x100);
        }
    }
    None
}

/// Where the commands' addresses are free: past the table, where address 0 is DMEM's.
fn find_low(lab: &Lab) -> usize {
    if lab.base != 0 {
        return 0;
    }
    let pattern: Vec<u8> = (0..128u32).map(|i| (i * 37 + 11) as u8).collect();
    let (mut ram, task) = lab.list(&[0x0B00_0080_0000_0000 | u64::from(LAB + 0x1000)]);
    ram.put(LAB + 0x1000, &pattern);
    lle(&mut ram, &task, &[0; 4096])
        .and_then(|(dmem, _)| dmem.windows(128).position(|w| w == pattern))
        .map_or(0x3C0, |at| (at + 128).next_multiple_of(16).max(0x3C0))
}

fn main() -> ExitCode {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [mode, game, frames, rest @ ..] = a.as_slice() else {
        eprintln!("audio_lab tasks|each|eachv|made|madev GAME FRAMES[,FRAMES...] [GPU]");
        return ExitCode::from(2);
    };
    let file = match forge_app::files::read_game(std::path::Path::new(game), &["z64", "n64", "v64"])
    {
        Ok(file) => file,
        Err(why) => {
            println!("{why}");
            return ExitCode::from(1);
        }
    };
    let mut options = Options::default();
    options.graphics.device = Some(rest.first().cloned().unwrap_or_else(|| "Arc".into()));
    let Ok(mut console) = Console::new(&file, &options) else { return ExitCode::from(1) };
    let mut totals = BTreeMap::new();
    let mut now = 0u64;
    for stop in frames.split(',').filter_map(|f| f.parse::<u64>().ok()) {
        while now < stop {
            if console.run_frame([Pad::default(); 4], false).is_err() {
                return ExitCode::from(1);
            }
            now += 1;
        }
        let mut memory = console.memory().to_vec();
        let tasks = find_tasks(&memory);
        memory.resize(0x100_0000, 0);
        for task in tasks {
            let mut ram = Ram(memory.clone());
            let kind = RspHle::new().try_execute_with_kind(&task, &mut ram).1;
            let mut lab = Lab { ram: Ram(memory.clone()), task, kind, base: 0, low: 0 };
            let base = find_base(&lab);
            lab.base = base.unwrap_or(0);
            lab.low = find_low(&lab);
            let mut counts = BTreeMap::new();
            for c in lab.commands() {
                *counts.entry((c >> 56) as u8).or_insert(0usize) += 1;
            }
            let end = lle(&mut Ram(memory.clone()), &task, &[0; 4096]).map(|(_, cycles)| cycles);
            println!(
                "frame {now} kind {kind:?} ucode {:x} data {:x}+{:x} list {:x}+{:x} base {base:x?} low {:x} cycles {end:?} ops {counts:x?}",
                task.ucode,
                task.ucode_data,
                task.ucode_data_size,
                task.data_ptr,
                task.data_size,
                lab.low
            );
            if mode.starts_with("made") && end.is_some() && kind != UcodeKind::Unknown {
                made(&lab, 4000, mode == "madev");
                return ExitCode::SUCCESS;
            }
            if mode.starts_with("each") && end.is_some() && kind != UcodeKind::Unknown {
                each(&lab, &mut totals, mode == "eachv");
            }
        }
    }
    print_totals(&totals);
    ExitCode::SUCCESS
}
