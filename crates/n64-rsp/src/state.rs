//! Savestates: all that the RSP has, with forge's [`Stateful`]. What it found ahead from IMEM is not in them.

use forge_state::{StateIo, Stateful, state_struct};

use crate::pipeline::{Pipeline, Stage};
use crate::vector::{Lanes, Vector};
use crate::{Direction, Rsp, Scalar};

/// Times are below this, so that no sum of them is too large. It is more than 30 years.
const LAST: u64 = 1 << 56;

state_struct!(Stage { load, written, vector_written });
state_struct!(Pipeline { single, stages });
state_struct!(Scalar { r, pc, next_pc, delay });
state_struct!(Vector {
    r,
    high,
    mid,
    low,
    unequal,
    carry,
    greater,
    compare,
    extension,
    divide_in,
    divide_out,
    divide_double,
});

impl Stateful for Lanes {
    fn state(&mut self, io: &mut StateIo) {
        self.0.state(io);
    }
}

impl Rsp {
    /// Whether it can be like this: it was loaded.
    fn is_sane(&self) -> bool {
        let flags = [
            &self.vector.unequal,
            &self.vector.carry,
            &self.vector.greater,
            &self.vector.compare,
            &self.vector.extension,
        ];
        let transfers = [&self.dma.pending, &self.dma.current];
        let due = if self.dma.busy == Direction::None {
            self.dma.due == u64::MAX && self.dma.full == Direction::None
        } else {
            self.dma.due < LAST
        };
        due && self.clock < LAST
            && self.scalar.r[0] == 0
            && self.scalar.pc < 0x1000
            && self.scalar.next_pc < 0x1000
            && self.pipeline.stages.iter().all(|stage| stage.written & 1 == 0)
            && flags.iter().all(|flags| flags.0.iter().all(|&lane| lane == 0 || lane == 0xffff))
            && transfers.iter().all(|transfer| {
                transfer.address & !0xff8 == 0
                    && transfer.ram_address & !0xff_fff8 == 0
                    && transfer.length & !0xff8 == 0
                    && transfer.skip & !0xff8 == 0
            })
    }

    /// Whether an RSP that was loaded can be like this at a time. It was saved at that time, after
    /// [`Rsp::run_to`]. If not, it could have to catch up with any number of steps, or wait for a time that
    /// is far away, so that it cannot be used.
    #[must_use]
    pub fn fits(&self, at: u64) -> bool {
        // No row takes a second.
        let soon = |time: u64| time > at && time <= at.saturating_add(62_500_000);
        let late = at.saturating_add(Self::LONGEST_STEP);
        self.clock <= late
            && (self.status.halted || self.clock > at)
            && (!self.dma.is_busy() || soon(self.dma.due))
    }
}

impl Stateful for Rsp {
    /// It is a section of its own. After it has failed, another state has to be loaded, or
    /// [`Rsp::reset`] be called. It does not know the time: [`Rsp::fits`] looks at that.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"RSP ", 1, |io, _| {
            let Self {
                clock,
                status,
                dma,
                pipeline,
                scalar,
                vector,
                dmem,
                imem,
                cache: _,
                wait: _,
                blocks: _,
                mark: _,
                recompiler: _,
                accesses: _,
                calls: _,
            } = self;
            clock.state(io);
            status.state(io);
            dma.state(io);
            pipeline.state(io);
            scalar.state(io);
            vector.state(io);
            io.bytes(&mut dmem[..]);
            io.bytes(&mut imem[..]);
        });
        if io.loading() {
            if io.failed().is_none() && !self.is_sane() {
                io.fail("the RSP cannot be like this");
            }
            self.forget_code();
        }
    }
}
