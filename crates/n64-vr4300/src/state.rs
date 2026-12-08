//! Savestates: all of the processor, with forge's [`Stateful`]. What can be found again is not in it, and is
//! forgotten when one is loaded.

use forge_state::{StateIo, Stateful, state_struct};

use crate::buffer::{Buffer, Write};
use crate::cache::{DataCache, InstructionCache};
use crate::cop0::{Cop0, Waiting};
use crate::cop1::Cop1;
use crate::processor::{Fault, Pipe, Registers, Vr4300};
use crate::tlb::{Entry, Micro, Tlb};
use crate::{BEHIND, timing};

state_struct!(Registers { general, hi, lo, linked });
state_struct!(Waiting { due, value, register });
state_struct!(Cop1 { registers, control });
state_struct!(Write { ready, data, address, kind, mask });
state_struct!(Buffer { writes, count, leaving, free_at });
state_struct!(Entry { mask, high, low, global });
state_struct!(Micro { page, physical, cached });
state_struct!(Tlb { entries, micro });
state_struct!(InstructionCache { words, tags });
state_struct!(DataCache { words, tags });
state_struct!(Cop0 {
    status,
    cause,
    pins,
    config,
    entry_hi,
    entry_lo,
    page_mask,
    index,
    wired,
    random_bit,
    random_from,
    context,
    xcontext,
    bad_vaddr,
    count_base,
    compare,
    timer_at,
    epc,
    error_epc,
    ll_addr,
    watch_lo,
    watch_hi,
    parity_error,
    tag_lo,
    waiting,
});
state_struct!(Pipe {
    pc,
    next,
    needed,
    waited,
    waited_fetch,
    after_store,
    filled_at,
    filling,
    word,
    next_word,
    delayed,
    fault,
    fault_at,
    stage,
    is_waiting,
    since,
});

/// Times and counts are below this, so that no sum of them is too large. It is over 20 years.
const LAST: u64 = 1 << 56;

impl Vr4300 {
    /// Whether the processor can be like this: it was loaded. What is not here can have any value.
    fn is_sane(&self) -> bool {
        let Pipe { waited, waited_fetch, filled_at, since, after_store, fault, fault_at, .. } =
            self.pipe;
        let Buffer { writes, count, leaving, free_at } = &self.buffer;
        let [a, b] = self.cop0.waiting;
        let times = [
            self.now,
            self.instructions,
            waited,
            waited_fetch,
            filled_at,
            since,
            after_store,
            fault_at,
            *free_at,
            a.due,
            b.due,
            self.cop0.random_from,
        ];
        times.iter().all(|&time| time < LAST)
            && writes.iter().all(|write| write.ready < LAST)
            && self.cop0.timer_at < 2 * LAST
            && self.instructions > 0
            && (fault == Fault::None || (0..=1).contains(&fault_at.wrapping_sub(self.instructions)))
            && waited >= waited_fetch
            && since <= self.now
            && filled_at <= self.now + timing::REST_OF_LINE
            && (*count == 0 || self.buffer.due() + BEHIND >= self.now)
            && self.registers.general[0] == 0
            && self.cop0.wired < 64
            && *count <= timing::BUFFER
            && *leaving <= timing::BUFFER
            && !self.buffer.is_too_full()
            && a.register < 32
            && b.register < 32
    }
}

impl Stateful for Vr4300 {
    /// It is a section of its own. After it has failed, another state has to be loaded.
    fn state(&mut self, io: &mut StateIo) {
        io.section(*b"CPU ", 1, |io, _| {
            let Self {
                now,
                instructions,
                scratch: _,
                pipe,
                registers,
                cop1,
                cop0,
                buffer,
                is_stopped,
                has_nmi,
                tlb,
                data,
                code,
                needs_cache: _,
            } = self;
            io.io(now);
            io.io(instructions);
            io.io(pipe);
            io.io(registers);
            io.io(cop1);
            io.io(cop0);
            io.io(buffer);
            io.io(is_stopped);
            io.io(has_nmi);
            io.io(tlb);
            io.io(data);
            io.io(code);
        });
        if io.loading() {
            if io.failed().is_some() || !self.is_sane() {
                io.fail("the processor cannot be like this");
                *self = Self::new();
            }
            self.rebuild();
        }
    }
}

impl Vr4300 {
    /// **For developers:** the parts that the other functions do not show, each as the bytes of its state, so that two processors can be
    /// compared part by part: the TLB with its micro-TLB, the data cache, the instruction cache, the write buffer, and the link bit. It
    /// changes nothing.
    #[must_use]
    pub fn inner_states(&self) -> [(&'static str, Vec<u8>); 5] {
        fn bytes(mut part: impl Stateful) -> Vec<u8> {
            let mut io = StateIo::save();
            part.state(&mut io);
            io.into_bytes()
        }
        [
            ("tlb", bytes(self.tlb.clone())),
            ("data_cache", bytes(self.data.clone())),
            ("instruction_cache", bytes(self.code.clone())),
            ("write_buffer", bytes(self.buffer.clone())),
            ("link_bit", bytes(self.registers.linked)),
        ]
    }
}
