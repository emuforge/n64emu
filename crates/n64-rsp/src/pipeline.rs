// Ported from ares (https://github.com/ares-emulator/ares), commit 1875ec6ec4942e162b1ac84ed482dc8d960ed69f:
// ares/n64/rsp/rsp.hpp (how long steps take).
//
// Copyright (c) 2004-2025 ares team, Near et al
//
// Permission to use, copy, modify, and/or distribute this software for any
// purpose with or without fee is hereby granted, provided that the above
// copyright notice and this permission notice appear in all copies.
//
// THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
// WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
// MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
// ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
// WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
// ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
// OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
//
// What emuforge changed is under MPL-2.0 (COPYING): it is in Rust, counts in RCP cycles, and keeps
// apart what is within a step and what is kept between steps.

//! How long instructions take. A step is one instruction or two that run beside each other, and takes
//! one cycle. It waits for what the three steps before it do.

use crate::decode::{BRANCH, Instruction, LOAD, STORE};

/// What one of the last steps left behind for those after it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Stage {
    /// Whether it had a load.
    pub load: bool,
    /// The scalar registers that it loads.
    pub written: u32,
    /// The vector registers that it writes.
    pub vector_written: u32,
}

/// What is between two steps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Pipeline {
    /// Whether the next step can have only one instruction.
    pub single: bool,
    /// The last three steps, with the newest first. A cycle of waiting is an empty one.
    pub stages: [Stage; 3],
}

/// What the instructions of one step use together.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Step {
    stage: Stage,
    flags: u8,
    read: u32,
    vector_read: u32,
}

impl Step {
    /// Adds an instruction.
    #[inline(always)]
    pub(crate) fn issue(&mut self, instruction: &Instruction) {
        self.stage.load |= instruction.has(LOAD);
        self.stage.written |= instruction.written;
        self.stage.vector_written |= instruction.vector_written;
        self.flags |= instruction.flags;
        self.read |= instruction.read;
        self.vector_read |= instruction.vector_read;
    }
}

impl Pipeline {
    /// The pipeline after a delay slot whose jump or branch was taken, to this address: a cycle of nothing, and an instruction at an odd
    /// word is then alone. As the interpreter's step does it.
    #[must_use]
    pub fn jumped(mut self, target: u16) -> Self {
        self.stall();
        self.single |= target & 4 != 0;
        self
    }

    /// A step of nothing. The caller counts the cycle.
    #[inline(always)]
    pub(crate) fn stall(&mut self) {
        self.stages = [Stage::default(), self.stages[0], self.stages[1]];
    }

    /// Lets this many cycles pass without an instruction, and gives their number.
    #[inline(always)]
    fn wait(&mut self, cycles: u32) -> u32 {
        for _ in 0..cycles {
            self.stall();
        }
        cycles
    }

    /// Ends a step, and gives the cycles that it took. It waits first until the steps before it have
    /// written the scalar registers that it reads, and then the vector registers. At last, a store waits until
    /// no load is two steps before it. Each wait moves the older steps back, which can make the next one shorter.
    #[inline(always)]
    pub(crate) fn finish(&mut self, step: &Step) -> u32 {
        let mut cycles = 1;
        let [last, second, _] = &self.stages;
        cycles += self.wait(if step.read & last.written != 0 {
            2
        } else if step.read & second.written != 0 {
            1
        } else {
            0
        });
        let [last, second, third] = &self.stages;
        cycles += self.wait(if step.vector_read & last.vector_written != 0 {
            3
        } else if step.vector_read & second.vector_written != 0 {
            2
        } else if step.vector_read & third.vector_written != 0 {
            1
        } else {
            0
        });
        if step.flags & STORE != 0 {
            while self.stages[1].load {
                cycles += self.wait(1);
            }
        }
        self.single = step.flags & BRANCH != 0;
        self.stages = [step.stage, self.stages[0], self.stages[1]];
        cycles
    }
}
